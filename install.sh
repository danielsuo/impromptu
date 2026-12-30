#!/bin/sh
# Idempotent, POSIX-portable installer for the standalone Impromptu (`imp`) server.
#
# Usage:
#   curl -fsSL https://suo.is/imp | sh
#   curl -fsSL https://raw.githubusercontent.com/danielsuo/impromptu/main/install.sh | sh
#   curl -fsSL https://github.com/danielsuo/impromptu/releases/latest/download/install.sh | sh
#
# Environment overrides:
#   IMP_CHANNEL           Install/update channel: "release" (default) or "head"
#   IMP_VERSION           Release tag (e.g. v0.4.0) or "latest" (default: latest)
#   IMP_INSTALL_DIR       Destination directory for `imp` (default: $HOME/.local/bin)
#   IMP_SRC_DIR           Managed git checkout for --head (default: $HOME/.local/share/impromptu/src)
#   IMP_RELEASE_BASE_URL  Release base URL (default: https://github.com/danielsuo/impromptu/releases)
#                         Expects <base>/download/<tag>/<file> and <base>/latest/download/<file>
#   IMP_SKIP_DEPS         Set to 1/true to skip prerequisite installation
#   IMP_NO_MODIFY_PATH    Set to 1/true to skip updating shell profile PATH
#   IMP_NO_SETUP          Set to 1/true to skip automatic first-time `imp up --setup` and Tailscale auto-discovery
#   IMP_NO_TAILSCALE      Set to 1/true to skip automatic Tailscale discovery (same as --no-tailscale)
#   TAILSCALE_AUTHKEY     Optional Tailscale auth key for logged-out --tailscale (never in argv)
#   GITHUB_TOKEN/GH_TOKEN Optional token for private-repo GitHub downloads/clones
#                         (used only for the default repo; never placed in argv)

# Wrap the entire script so a truncated piped download never executes.
{
set -eu

IMP_REPO="danielsuo/impromptu"
IMP_DEFAULT_BASE_URL="https://github.com/${IMP_REPO}/releases"
IMP_DEFAULT_GIT_URL="https://github.com/${IMP_REPO}.git"
IMP_DEFAULT_BRANCH="main"
IMP_GITHUB_API_BASE="https://api.github.com/repos/${IMP_REPO}"
IMP_TAILSCALE_INSTALL_URL="https://tailscale.com/install.sh"
IMP_TAILSCALE_DNS_ADMIN_URL="https://login.tailscale.com/admin/dns"
IMP_TAILSCALE_DEFAULT_APP_CLI="/Applications/Tailscale.app/Contents/MacOS/Tailscale"
IMP_TAILSCALE_PROBE_TIMEOUT_SECS=2
IMP_RUSTUP_INIT_URL="https://sh.rustup.rs"
IMP_PATH_BEGIN="# >>> impromptu >>>"
IMP_PATH_END="# <<< impromptu <<<"
IMP_DEFAULT_PORT=7700
IMP_DEFAULT_HTTPS_PORT=443
IMP_MIN_GLIBC_MAJOR=2
IMP_MIN_GLIBC_MINOR=39
IMP_MIN_RUST_MAJOR=1
IMP_MIN_RUST_MINOR=93

IMP_INVOKED_AS="${0:-}"
IMP_DISTRO=""
IMP_DISTRO_LIKE=""
IMP_TMP_DIR=""
IMP_STAGED_BIN=""
IMP_STAGED_META=""
IMP_STAGED_PROFILE=""
IMP_STAGED_SRC=""
IMP_INSTALLED_CHANNEL=""
IMP_INSTALLED_SOURCE_DIR=""
IMP_INSTALLED_GIT_URL=""
IMP_BUILD_SUMMARY=""
IMP_APT_UPDATED=0
IMP_ASSUME_YES=0

log() {
  printf '[imp-install] %s\n' "$*"
}

warn() {
  printf '[imp-install] warning: %s\n' "$*" >&2
}

die() {
  printf '[imp-install] error: %s\n' "$*" >&2
  exit 1
}

cleanup() {
  if [ -n "${IMP_STAGED_BIN}" ] && [ -e "${IMP_STAGED_BIN}" ]; then
    rm -f "${IMP_STAGED_BIN}" 2>/dev/null || true
  fi
  if [ -n "${IMP_STAGED_META}" ] && [ -e "${IMP_STAGED_META}" ]; then
    rm -f "${IMP_STAGED_META}" 2>/dev/null || true
  fi
  if [ -n "${IMP_STAGED_PROFILE}" ] && [ -e "${IMP_STAGED_PROFILE}" ]; then
    rm -f "${IMP_STAGED_PROFILE}" 2>/dev/null || true
  fi
  if [ -n "${IMP_STAGED_SRC}" ] && [ -d "${IMP_STAGED_SRC}" ]; then
    rm -rf "${IMP_STAGED_SRC}" 2>/dev/null || true
  fi
  if [ -n "${IMP_TMP_DIR}" ] && [ -d "${IMP_TMP_DIR}" ]; then
    rm -rf "${IMP_TMP_DIR}" 2>/dev/null || true
  fi
}

usage() {
  cat <<EOF
Install the standalone Impromptu (imp) server binary and initialize local config/state
on macOS (arm64/x86_64) or Linux (x86_64/arm64), auto-configuring private HTTPS when
Tailscale is already running (opt out with --no-tailscale).

Usage:
  install.sh [OPTIONS]

Core install options:
  --release             Install a SHA-256-verified GitHub Release binary (default) and pin
                        install.toml to channel = "release" to track new GitHub Releases
  --head                Clone or fast-forward a managed git checkout of ${IMP_DEFAULT_BRANCH} HEAD, build
                        with Cargo, and pin install.toml to channel = "head" (tracks origin/${IMP_DEFAULT_BRANCH})
  --channel <CHANNEL>   Select install/update channel: "release" (default) or "head"
  --src-dir <DIR>       Managed git checkout path for --head
                        (default: \${XDG_DATA_HOME:-\$HOME/.local/share}/impromptu/src)
  --version <TAG>       Install a specific semver tag (e.g. v0.4.0) or "latest"
  --prefix <DIR>        Install prefix (installs binary to <DIR>/bin/imp; default: \$HOME/.local)
  --install-dir <DIR>   Exact binary directory (default: \$HOME/.local/bin; mutually exclusive with --prefix)
  --from-source         Build imp from source with Cargo (uses local checkout if run inside one,
                        otherwise clones ${IMP_DEFAULT_BRANCH} HEAD or fetches --version <TAG> from GitHub)
  --port, --ui-port <PORT>
                        Local loopback port for UI/service/Tailscale (1-65535; default: ${IMP_DEFAULT_PORT})
  --dry-run             Print planned actions without writing files or running host commands
  -y, --yes             Run non-interactively (assume yes; never block on interactive prompts)
  --skip-deps           Skip checking/installing host packages via package manager
  --no-modify-path      Do not update shell profile files to add install dir to PATH
  --no-setup            Skip automatic interactive 'imp up --setup' and Tailscale auto-discovery
  -h, --help            Show this help message

Local-hosting add-ons (--with-service and --pair are strictly opt-in):
  --with-service        Install & start a user service (systemd --user on Linux, launchd on macOS)
                        serving the web UI + SQLite state on 127.0.0.1:<port>
  --tailscale, --with-tailscale
                        Strictly configure private tailnet HTTPS via 'tailscale serve --bg --https=<https-port> http://127.0.0.1:<port>'
                        (reuses an already-running node with zero re-auth, runs 'tailscale up' when logged out,
                        and prompts before installing Tailscale only on an interactive TTY; never enables Funnel).
                        Without this flag, an already-running Tailscale node is auto-discovered non-fatally.
  --no-tailscale        Skip automatic Tailscale discovery and keep Impromptu localhost-only
                        (mutually exclusive with --tailscale / --with-tailscale)
  --tailscale-port, --https-port <PORT>
                        Tailscale Serve HTTPS port forwarded to 'imp up --tailscale' (1-65535; default: ${IMP_DEFAULT_HTTPS_PORT})
  --tailscale-authkey-file <PATH>
                        Read a Tailscale auth key from a file when logged out (passed via --auth-key=file:<PATH>;
                        requires --tailscale; raw keys on argv are rejected)
  --pair                After install (and service startup if --with-service), run 'imp pair' on an interactive TTY
                        to render a mobile/PWA pairing QR and 8-char code (skipped on --yes or non-TTY)

Environment variables:
  IMP_CHANNEL           Same as --channel ("release" or "head"; default: release)
  IMP_VERSION           Same as --version (default: latest)
  IMP_PREFIX            Same as --prefix (installs to <DIR>/bin)
  IMP_INSTALL_DIR       Same as --install-dir (default: \$HOME/.local/bin)
  IMP_HEAD              Set to 1 or true to clone/update and build remote ${IMP_DEFAULT_BRANCH} HEAD (same as --head)
  IMP_SRC_DIR           Same as --src-dir (default: \${XDG_DATA_HOME:-\$HOME/.local/share}/impromptu/src)
  IMP_FROM_SOURCE       Set to 1 or true to build from source with Cargo (same as --from-source)
  IMP_SOURCE_DIR        Local Impromptu source checkout for --from-source (auto-detected when run locally)
  IMP_GIT_URL           Git clone URL when building remote source (default: ${IMP_DEFAULT_GIT_URL})
  IMP_SOURCE_ARCHIVE_URL  Optional .tar.gz source archive URL (https:// or file://) for --head/--from-source
  IMP_PORT, IMP_UI_PORT Same as --port / --ui-port (default: ${IMP_DEFAULT_PORT})
  IMP_TAILSCALE         Set to 1 or true to enable --tailscale (also IMP_WITH_TAILSCALE)
  IMP_NO_TAILSCALE      Set to 1 or true to skip automatic Tailscale discovery (same as --no-tailscale)
  IMP_TAILSCALE_PORT, IMP_HTTPS_PORT
                        Same as --tailscale-port / --https-port (default: ${IMP_DEFAULT_HTTPS_PORT})
  IMP_TAILSCALE_AUTHKEY_FILE
                        Same as --tailscale-authkey-file
  TAILSCALE_AUTHKEY     Optional Tailscale auth key when logged out (written to a 0600 temp file, never in argv)
  IMP_PAIR              Set to 1 or true to enable --pair after install on an interactive TTY
  IMP_RELEASE_BASE_URL  Override release base URL (default: ${IMP_DEFAULT_BASE_URL})
                        Supports https://, http://, and file:// using the layout:
                        <base>/download/<tag>/<asset> and <base>/latest/download/<asset>
  IMP_SKIP_DEPS         Set to 1 or true to skip package-manager prerequisite installs
  IMP_NO_MODIFY_PATH    Set to 1 or true to leave shell profiles untouched
  IMP_NO_SETUP          Set to 1 or true to skip automatic first-time 'imp up --setup' and Tailscale auto-discovery
  GITHUB_TOKEN          Optional GitHub token for private-repo downloads/clones (or GH_TOKEN);
                        ignored when IMP_RELEASE_BASE_URL or IMP_GIT_URL is set.
EOF
}

is_truthy() {
  case "${1:-}" in
    1|true|TRUE|yes|YES) return 0 ;;
    0|false|FALSE|no|NO|"") return 1 ;;
    *) die "invalid boolean value '${1}' (expected 0, 1, true, or false)" ;;
  esac
}

has_cmd() {
  command -v "$1" >/dev/null 2>&1
}

normalize_version() {
  nv_raw="$1"
  if [ -z "${nv_raw}" ] || [ "${nv_raw}" = "latest" ]; then
    printf 'latest\n'
    return 0
  fi
  case "${nv_raw}" in
    *'
'*)
      die "invalid version '${nv_raw}': must be a single-line semver tag like v0.4.0"
      ;;
    [0-9]*)
      nv_raw="v${nv_raw}"
      ;;
  esac
  if ! printf '%s\n' "${nv_raw}" | LC_ALL=C grep -Eq '^v(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)(-[0-9A-Za-z-]+(\.[0-9A-Za-z-]+)*)?$'; then
    die "invalid version '${1}': expected 'latest' or semver tag vX.Y.Z[-prerelease]"
  fi
  printf '%s\n' "${nv_raw}"
}

detect_linux_distro() {
  IMP_DISTRO=""
  IMP_DISTRO_LIKE=""
  dld_file="${IMP_OS_RELEASE_PATH:-/etc/os-release}"
  [ -r "${dld_file}" ] || return 0
  # Parse ID / ID_LIKE as data (never source /etc/os-release).
  IMP_DISTRO="$(sed -n 's/^ID=//p' "${dld_file}" | head -n 1 | tr -d "\"'\r" | LC_ALL=C tr '[:upper:]' '[:lower:]' | tr -cd 'a-z0-9._-')"
  IMP_DISTRO_LIKE="$(sed -n 's/^ID_LIKE=//p' "${dld_file}" | head -n 1 | tr -d "\"'\r" | LC_ALL=C tr '[:upper:]' '[:lower:]' | tr -cd 'a-z0-9._ -')"
}

detect_platform() {
  dp_uname_s="$(uname -s 2>/dev/null || true)"
  dp_uname_m="$(uname -m 2>/dev/null || true)"

  case "${dp_uname_s}" in
    Linux) IMP_OS="linux" ;;
    Darwin) IMP_OS="darwin" ;;
    *) die "unsupported operating system '${dp_uname_s}' (supported: Linux, macOS)" ;;
  esac

  case "${dp_uname_m}" in
    x86_64|amd64) IMP_ARCH="x86_64" ;;
    aarch64|arm64) IMP_ARCH="aarch64" ;;
    *) die "unsupported architecture '${dp_uname_m}' (supported: x86_64/amd64, aarch64/arm64)" ;;
  esac

  if [ "${IMP_OS}" = "darwin" ] && [ "${IMP_ARCH}" = "x86_64" ] && has_cmd sysctl; then
    dp_rosetta="$(sysctl -in sysctl.proc_translated 2>/dev/null || true)"
    if [ "${dp_rosetta}" = "1" ]; then
      IMP_ARCH="aarch64"
      log "Detected macOS under Rosetta 2; selecting native aarch64-apple-darwin."
    fi
  fi

  case "${IMP_OS}" in
    linux)
      IMP_TARGET="${IMP_ARCH}-unknown-linux-gnu"
      detect_linux_distro
      ;;
    darwin)
      IMP_TARGET="${IMP_ARCH}-apple-darwin"
      IMP_DISTRO="macos"
      IMP_DISTRO_LIKE=""
      ;;
  esac
}

has_ca_certs() {
  if [ "${IMP_OS}" = "darwin" ]; then
    # macOS uses the native Security.framework trust store via rustls-platform-verifier.
    return 0
  fi
  if [ -n "${SSL_CERT_FILE:-}" ] && [ -r "${SSL_CERT_FILE}" ]; then
    return 0
  fi
  if [ -n "${SSL_CERT_DIR:-}" ] && [ -d "${SSL_CERT_DIR}" ]; then
    for hcc_entry in "${SSL_CERT_DIR}"/*; do
      if [ -e "${hcc_entry}" ]; then
        return 0
      fi
    done
  fi
  for hcc_path in \
    /etc/ssl/certs/ca-certificates.crt \
    /etc/pki/tls/certs/ca-bundle.crt \
    /etc/ssl/ca-bundle.pem \
    /etc/pki/ca-trust/extracted/pem/tls-ca-bundle.pem \
    /etc/ssl/cert.pem; do
    if [ -r "${hcc_path}" ]; then
      return 0
    fi
  done
  return 1
}

has_libgcc() {
  if [ "${IMP_OS}" != "linux" ]; then
    return 0
  fi
  if has_cmd ldconfig && ldconfig -p 2>/dev/null | grep -q 'libgcc_s\.so\.1'; then
    return 0
  fi
  for hlg_path in \
    /lib/libgcc_s.so.1 \
    /lib64/libgcc_s.so.1 \
    /usr/lib/libgcc_s.so.1 \
    /usr/lib64/libgcc_s.so.1 \
    /lib/x86_64-linux-gnu/libgcc_s.so.1 \
    /usr/lib/x86_64-linux-gnu/libgcc_s.so.1 \
    /lib/aarch64-linux-gnu/libgcc_s.so.1 \
    /usr/lib/aarch64-linux-gnu/libgcc_s.so.1; do
    if [ -e "${hlg_path}" ]; then
      return 0
    fi
  done
  return 1
}

is_musl_linux() {
  if [ "${IMP_OS}" != "linux" ]; then
    return 1
  fi
  if has_cmd ldd && ldd --version 2>&1 | grep -qi 'musl'; then
    return 0
  fi
  if [ -f /etc/alpine-release ]; then
    return 0
  fi
  return 1
}

has_glibc_loader() {
  case "${IMP_ARCH}" in
    x86_64)
      [ -e /lib64/ld-linux-x86-64.so.2 ] || [ -e /lib/ld-linux-x86-64.so.2 ]
      ;;
    aarch64)
      [ -e /lib/ld-linux-aarch64.so.1 ]
      ;;
    *)
      return 1
      ;;
  esac
}

check_linux_libc_notice() {
  if [ "${IMP_OS}" != "linux" ]; then
    return 0
  fi
  if is_musl_linux; then
    warn "Detected musl-based Linux. Prebuilt imp binaries target glibc (${IMP_TARGET}, glibc >= ${IMP_MIN_GLIBC_MAJOR}.${IMP_MIN_GLIBC_MINOR}); if execution fails, build from source with: cargo build --release -p impromptu --bin imp"
    return 0
  fi
  cll_ver=""
  if has_cmd getconf; then
    cll_ver="$(getconf GNU_LIBC_VERSION 2>/dev/null | awk '{print $2}' || true)"
  fi
  if [ -z "${cll_ver}" ] && has_cmd ldd; then
    cll_ver="$(ldd --version 2>/dev/null | head -n 1 | sed -n 's/.* \([0-9][0-9]*\.[0-9][0-9]*\)$/\1/p' || true)"
  fi
  if [ -n "${cll_ver}" ]; then
    cll_maj="${cll_ver%%.*}"
    cll_min="${cll_ver#*.}"
    cll_min="${cll_min%%.*}"
    case "${cll_maj}:${cll_min}" in
      *[!0-9:]*) ;;
      *)
        if [ "${cll_maj}" -lt "${IMP_MIN_GLIBC_MAJOR}" ] || {
          [ "${cll_maj}" -eq "${IMP_MIN_GLIBC_MAJOR}" ] && [ "${cll_min}" -lt "${IMP_MIN_GLIBC_MINOR}" ]
        }; then
          warn "Detected glibc ${cll_ver}; prebuilt Linux releases are built on Ubuntu 24.04 (glibc ${IMP_MIN_GLIBC_MAJOR}.${IMP_MIN_GLIBC_MINOR}). If imp fails to start, build from source with: cargo build --release -p impromptu --bin imp"
        fi
        ;;
    esac
  fi
}

has_usable_git() {
  if ! has_cmd git; then
    return 1
  fi
  if [ "${IMP_OS}" = "darwin" ] && [ "$(command -v git)" = "/usr/bin/git" ] && has_cmd xcode-select; then
    # Avoid invoking the /usr/bin/git shim when Command Line Tools are absent.
    xcode-select -p >/dev/null 2>&1
    return $?
  fi
  return 0
}

resolve_cc_bin() {
  rcb_raw="${CC:-cc}"
  rcb_bin="${rcb_raw#"${rcb_raw%%[![:space:]]*}"}"
  rcb_bin="${rcb_bin%%[[:space:]]*}"
  printf '%s\n' "${rcb_bin}"
}

has_usable_cc() {
  huc_bin="$(resolve_cc_bin)"
  if [ -z "${huc_bin}" ] || ! has_cmd "${huc_bin}"; then
    return 1
  fi
  if [ "${IMP_OS}" = "darwin" ] && has_cmd xcode-select; then
    case "$(command -v "${huc_bin}")" in
      /usr/bin/cc|/usr/bin/clang)
        # Avoid invoking the macOS CLT shim when Command Line Tools are absent.
        xcode-select -p >/dev/null 2>&1
        return $?
        ;;
    esac
  fi
  return 0
}

detect_pkg_manager() {
  if [ "${IMP_OS}" = "darwin" ]; then
    if has_cmd brew; then
      printf 'brew\n'
      return 0
    fi
    printf '\n'
    return 0
  fi
  # Prefer the native package manager for the /etc/os-release distro family when present.
  for dpm_id in ${IMP_DISTRO} ${IMP_DISTRO_LIKE}; do
    dpm_cands=""
    case "${dpm_id}" in
      debian|ubuntu|linuxmint|pop|raspbian|kali|elementary|zorin|devuan) dpm_cands="apt-get" ;;
      fedora|rhel|centos|rocky|almalinux|ol|amzn|nobara) dpm_cands="dnf yum" ;;
      arch|manjaro|endeavouros|artix|cachyos|garuda) dpm_cands="pacman" ;;
      alpine|postmarketos) dpm_cands="apk" ;;
    esac
    for dpm_mgr in ${dpm_cands}; do
      if has_cmd "${dpm_mgr}"; then
        printf '%s\n' "${dpm_mgr}"
        return 0
      fi
    done
  done
  for dpm_mgr in apt-get dnf yum pacman apk; do
    if has_cmd "${dpm_mgr}"; then
      printf '%s\n' "${dpm_mgr}"
      return 0
    fi
  done
  printf '\n'
}

map_dep_to_pkg() {
  mdp_mgr="$1"
  mdp_dep="$2"
  case "${mdp_dep}" in
    curl|tar|gzip|bash|git|cmake)
      printf '%s\n' "${mdp_dep}"
      ;;
    cc)
      case "${mdp_mgr}" in
        apt-get) printf 'build-essential\n' ;;
        dnf|yum) printf 'gcc gcc-c++ make\n' ;;
        pacman) printf 'base-devel\n' ;;
        apk) printf 'build-base\n' ;;
        *) printf '\n' ;;
      esac
      ;;
    pkg-config)
      case "${mdp_mgr}" in
        apt-get|brew) printf 'pkg-config\n' ;;
        dnf|yum) printf 'pkgconf-pkg-config\n' ;;
        pacman|apk) printf 'pkgconf\n' ;;
        *) printf '\n' ;;
      esac
      ;;
    ca-certificates)
      if [ "${mdp_mgr}" = "brew" ]; then
        printf '\n'
      else
        printf 'ca-certificates\n'
      fi
      ;;
    sha256)
      printf 'coreutils\n'
      ;;
    libgcc)
      case "${mdp_mgr}" in
        apt-get) printf 'libgcc-s1\n' ;;
        dnf|yum|apk) printf 'libgcc\n' ;;
        pacman) printf 'gcc-libs\n' ;;
        *) printf '\n' ;;
      esac
      ;;
    gcompat)
      if [ "${mdp_mgr}" = "apk" ]; then
        printf 'gcompat\n'
      else
        printf '\n'
      fi
      ;;
    ps)
      case "${mdp_mgr}" in
        apt-get|apk) printf 'procps\n' ;;
        dnf|yum|pacman) printf 'procps-ng\n' ;;
        *) printf '\n' ;;
      esac
      ;;
    sandbox)
      case "${mdp_mgr}" in
        apt-get|dnf|yum|pacman|apk) printf 'util-linux\n' ;;
        *) printf '\n' ;;
      esac
      ;;
    *)
      printf '\n'
      ;;
  esac
}

append_unique() {
  au_list="$1"
  au_item="$2"
  if [ -z "${au_item}" ]; then
    printf '%s\n' "${au_list}"
    return 0
  fi
  case " ${au_list} " in
    *" ${au_item} "*) printf '%s\n' "${au_list}" ;;
    *)
      if [ -z "${au_list}" ]; then
        printf '%s\n' "${au_item}"
      else
        printf '%s %s\n' "${au_list}" "${au_item}"
      fi
      ;;
  esac
}

collect_missing_required() {
  cmr_need_http="$1"
  cmr_need_curl="$2"
  cmr_list=""

  if [ "${cmr_need_curl}" = "1" ]; then
    if ! has_cmd curl; then
      cmr_list="$(append_unique "${cmr_list}" "curl")"
    fi
  elif [ "${cmr_need_http}" = "1" ]; then
    if ! has_cmd curl && ! has_cmd wget; then
      cmr_list="$(append_unique "${cmr_list}" "curl")"
    fi
  fi
  if ! has_cmd tar; then
    cmr_list="$(append_unique "${cmr_list}" "tar")"
  fi
  if ! has_cmd gzip; then
    cmr_list="$(append_unique "${cmr_list}" "gzip")"
  fi
  if ! has_cmd sha256sum && ! has_cmd shasum; then
    cmr_list="$(append_unique "${cmr_list}" "sha256")"
  fi
  if ! has_ca_certs; then
    cmr_list="$(append_unique "${cmr_list}" "ca-certificates")"
  fi
  if ! has_cmd bash; then
    cmr_list="$(append_unique "${cmr_list}" "bash")"
  fi
  if [ "${IMP_OS}" = "linux" ]; then
    if ! has_libgcc; then
      cmr_list="$(append_unique "${cmr_list}" "libgcc")"
    fi
    if is_musl_linux && ! has_glibc_loader; then
      cmr_list="$(append_unique "${cmr_list}" "gcompat")"
    fi
  fi
  printf '%s\n' "${cmr_list}"
}

collect_missing_optional() {
  cmo_list=""
  if ! has_usable_git; then
    cmo_list="$(append_unique "${cmo_list}" "git")"
  fi
  if [ "${IMP_OS}" = "linux" ]; then
    if ! has_cmd ps; then
      cmo_list="$(append_unique "${cmo_list}" "ps")"
    fi
    if ! has_cmd unshare || ! has_cmd prlimit; then
      cmo_list="$(append_unique "${cmo_list}" "sandbox")"
    fi
  fi
  printf '%s\n' "${cmo_list}"
}

format_install_hint() {
  fih_mgr="$1"
  fih_pkgs="$2"
  case "${fih_mgr}" in
    apt-get) printf 'apt-get update && apt-get install -y --no-install-recommends %s\n' "${fih_pkgs}" ;;
    dnf) printf 'dnf install -y %s\n' "${fih_pkgs}" ;;
    yum) printf 'yum install -y %s\n' "${fih_pkgs}" ;;
    pacman) printf 'pacman -Sy --noconfirm --needed %s\n' "${fih_pkgs}" ;;
    apk) printf 'apk add --no-cache %s\n' "${fih_pkgs}" ;;
    brew) printf 'brew install %s\n' "${fih_pkgs}" ;;
    *) printf 'install: %s\n' "${fih_pkgs}" ;;
  esac
}

run_with_priv() {
  rwp_mode="$1"
  shift
  # shellcheck disable=SC2024
  case "${rwp_mode}" in
    direct) "$@" ;;
    sudo-n) sudo -n "$@" ;;
    sudo-tty) sudo "$@" </dev/tty ;;
    *) return 1 ;;
  esac
}

resolve_priv_mode() {
  rpm_mgr="$1"
  rpm_allow_prompt="$2"
  rpm_uid="$(id -u 2>/dev/null || printf '1000')"

  if [ "${rpm_mgr}" = "brew" ]; then
    if [ "${rpm_uid}" = "0" ]; then
      printf 'brew-root\n'
    else
      printf 'direct\n'
    fi
    return 0
  fi
  if [ "${rpm_uid}" = "0" ]; then
    printf 'direct\n'
    return 0
  fi
  if has_cmd sudo; then
    if sudo -n true >/dev/null 2>&1; then
      printf 'sudo-n\n'
      return 0
    fi
    if [ "${rpm_allow_prompt}" = "1" ] && { [ -t 0 ] || [ -t 1 ]; } && (: </dev/tty) 2>/dev/null; then
      printf 'sudo-tty\n'
      return 0
    fi
    printf 'sudo-unavail\n'
    return 0
  fi
  printf 'no-sudo\n'
}

install_pkg_list() {
  ipl_mgr="$1"
  ipl_priv="$2"
  ipl_pkgs="$3"

  # Package names come strictly from map_dep_to_pkg (no spaces or glob chars).
  set -f
  # shellcheck disable=SC2086
  set -- ${ipl_pkgs}
  set +f

  case "${ipl_mgr}" in
    apt-get)
      if [ "${IMP_APT_UPDATED}" = "0" ]; then
        run_with_priv "${ipl_priv}" env DEBIAN_FRONTEND=noninteractive apt-get update -qq || return 1
        IMP_APT_UPDATED=1
      fi
      run_with_priv "${ipl_priv}" env DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends "$@"
      ;;
    dnf)
      run_with_priv "${ipl_priv}" dnf install -y "$@"
      ;;
    yum)
      run_with_priv "${ipl_priv}" yum install -y "$@"
      ;;
    pacman)
      run_with_priv "${ipl_priv}" pacman -Sy --noconfirm --needed "$@"
      ;;
    apk)
      run_with_priv "${ipl_priv}" apk add --no-cache "$@"
      ;;
    brew)
      brew install "$@"
      ;;
    *)
      return 1
      ;;
  esac
}

map_deps_to_pkgs() {
  mdps_mgr="$1"
  mdps_deps="$2"
  mdps_out=""
  for mdps_dep in ${mdps_deps}; do
    mdps_pkg="$(map_dep_to_pkg "${mdps_mgr}" "${mdps_dep}")"
    for mdps_one in ${mdps_pkg}; do
      mdps_out="$(append_unique "${mdps_out}" "${mdps_one}")"
    done
  done
  printf '%s\n' "${mdps_out}"
}

can_auto_install_deps() {
  [ "${IMP_ASSUME_YES}" = "1" ] || { [ -z "${CI:-}" ] && has_interactive_tty; }
}

format_sudo_hint() {
  fsh_mgr="$1"
  fsh_hint="$2"
  if [ "${fsh_mgr}" = "apt-get" ]; then
    printf "sudo sh -c '%s'\n" "${fsh_hint}"
  else
    printf 'sudo %s\n' "${fsh_hint}"
  fi
}

install_required_deps() {
  ird_mgr="$1"
  ird_deps="$2"
  [ -n "${ird_deps}" ] || return 0

  if [ -z "${ird_mgr}" ]; then
    if [ "${IMP_OS}" = "darwin" ]; then
      die "missing required prerequisites (${ird_deps}) and Homebrew (brew) was not found. Install them manually (or install Homebrew from https://brew.sh) and re-run."
    fi
    die "missing required prerequisites (${ird_deps}) and no supported package manager (apt-get, dnf, yum, pacman, apk) was found. Install them manually and re-run."
  fi
  ird_pkgs="$(map_deps_to_pkgs "${ird_mgr}" "${ird_deps}")"
  if [ -z "${ird_pkgs}" ]; then
    die "missing required prerequisites (${ird_deps}) with no package mapping for ${ird_mgr}. Install them manually or build from source: cargo build --release -p impromptu --bin imp"
  fi
  ird_hint="$(format_install_hint "${ird_mgr}" "${ird_pkgs}")"
  ird_allow_prompt=1
  if [ "${IMP_ASSUME_YES}" = "1" ]; then
    ird_allow_prompt=0
  fi
  ird_priv="$(resolve_priv_mode "${ird_mgr}" "${ird_allow_prompt}")"
  case "${ird_priv}" in
    direct|sudo-n|sudo-tty)
      if ! can_auto_install_deps; then
        ird_cmd="${ird_hint}"
        if [ "${ird_priv}" != "direct" ]; then
          ird_cmd="$(format_sudo_hint "${ird_mgr}" "${ird_hint}")"
        fi
        die "missing required prerequisites (${ird_pkgs}); running non-interactively without --yes. Run: ${ird_cmd} (or re-run with --yes)."
      fi
      log "Installing missing required prerequisites via ${ird_mgr}: ${ird_pkgs}"
      if ! install_pkg_list "${ird_mgr}" "${ird_priv}" "${ird_pkgs}"; then
        die "failed to install required prerequisites (${ird_pkgs}). Run manually and retry: ${ird_hint}"
      fi
      ;;
    brew-root)
      die "missing required prerequisites (${ird_pkgs}); refusing to run Homebrew as root. Re-run as a non-root user or run: ${ird_hint}"
      ;;
    no-sudo)
      die "missing required prerequisites (${ird_pkgs}), running as non-root without sudo. Run as root: ${ird_hint}"
      ;;
    sudo-unavail)
      die "missing required prerequisites (${ird_pkgs}), and non-interactive sudo is unavailable. Run with privileges: $(format_sudo_hint "${ird_mgr}" "${ird_hint}")"
      ;;
  esac
}

install_optional_deps() {
  iod_mgr="$1"
  iod_deps="$2"
  [ -n "${iod_deps}" ] || return 0

  if [ -z "${iod_mgr}" ]; then
    if [ "${IMP_OS}" = "darwin" ]; then
      warn "Skipping optional tools (${iod_deps}); install Xcode Command Line Tools (xcode-select --install) or Homebrew if you use git-backed plugins or workspaces."
    else
      warn "Skipping optional tools (${iod_deps}); no supported package manager detected (used for git plugins/workspaces, process inspection, and Linux unshare/prlimit sandboxing)."
    fi
    return 0
  fi
  iod_pkgs="$(map_deps_to_pkgs "${iod_mgr}" "${iod_deps}")"
  [ -n "${iod_pkgs}" ] || return 0
  iod_hint="$(format_install_hint "${iod_mgr}" "${iod_pkgs}")"
  # Never prompt for a sudo password solely for optional tools.
  iod_priv="$(resolve_priv_mode "${iod_mgr}" "0")"
  case "${iod_priv}" in
    direct|sudo-n)
      if ! can_auto_install_deps; then
        warn "Skipping optional tools (${iod_pkgs}) in non-interactive mode without --yes. Install with: ${iod_hint}"
        return 0
      fi
      log "Installing optional tools via ${iod_mgr}: ${iod_pkgs}"
      if ! install_pkg_list "${iod_mgr}" "${iod_priv}" "${iod_pkgs}"; then
        warn "Could not install optional tools (${iod_pkgs}); continuing. Install later with: ${iod_hint}"
      fi
      ;;
    brew-root)
      warn "Skipping optional tools (${iod_pkgs}); Homebrew cannot run as root. Install as a non-root user: ${iod_hint}"
      ;;
    *)
      warn "Skipping optional tools (${iod_pkgs}) without root/passwordless sudo. Install later if needed: ${iod_hint}"
      ;;
  esac
}

ensure_prerequisites() {
  ep_need_http="$1"
  ep_need_curl="$2"
  ep_skip="$3"

  check_linux_libc_notice

  if [ "${ep_skip}" = "1" ]; then
    log "Skipping package-manager prerequisite checks (IMP_SKIP_DEPS=1)."
    if [ "${ep_need_curl}" = "1" ] && ! has_cmd curl; then
      die "curl is required for authenticated GitHub API downloads"
    fi
    if [ "${ep_need_http}" = "1" ] && ! has_cmd curl && ! has_cmd wget; then
      die "curl or wget is required to download releases"
    fi
    has_cmd tar || die "tar is required to extract the release archive"
    has_cmd gzip || die "gzip is required to decompress the release archive"
    if ! has_cmd sha256sum && ! has_cmd shasum; then
      die "sha256sum or shasum is required to verify SHA256SUMS"
    fi
    return 0
  fi

  ep_req="$(collect_missing_required "${ep_need_http}" "${ep_need_curl}")"
  ep_opt="$(collect_missing_optional)"

  if [ -z "${ep_req}" ] && [ -z "${ep_opt}" ]; then
    log "All host prerequisites are present (SQLite and rustls are bundled in imp)."
    return 0
  fi

  ep_mgr="$(detect_pkg_manager)"
  if [ -n "${ep_req}" ]; then
    install_required_deps "${ep_mgr}" "${ep_req}"
    ep_still="$(collect_missing_required "${ep_need_http}" "${ep_need_curl}")"
    if [ -n "${ep_still}" ]; then
      die "required prerequisites are still missing after installation: ${ep_still}"
    fi
  fi
  install_optional_deps "${ep_mgr}" "${ep_opt}"
}

# Source-build native deps (from Cargo.toml/Cargo.lock & release.yml):
# - libsqlite3-sys is bundled (rusqlite `bundled`) and TLS uses rustls/aws-lc-rs,
#   so NO system OpenSSL or SQLite dev packages are required.
# - cc (+ libc headers/make) is required for libsqlite3-sys and aws-lc-sys;
#   cmake and pkg-config are installed alongside for aws-lc-sys fallback parity.
collect_missing_build_required() {
  cmbr_need_git="$1"
  cmbr_need_archive="$2"
  cmbr_need_http="$3"
  cmbr_need_curl="$4"
  cmbr_list=""

  if [ "${cmbr_need_curl}" = "1" ]; then
    if ! has_cmd curl; then
      cmbr_list="$(append_unique "${cmbr_list}" "curl")"
    fi
  elif [ "${cmbr_need_http}" = "1" ]; then
    if ! has_cmd curl && ! has_cmd wget; then
      cmbr_list="$(append_unique "${cmbr_list}" "curl")"
    fi
  fi
  if [ "${cmbr_need_git}" = "1" ] && ! has_usable_git; then
    cmbr_list="$(append_unique "${cmbr_list}" "git")"
  fi
  if [ "${cmbr_need_archive}" = "1" ]; then
    has_cmd tar || cmbr_list="$(append_unique "${cmbr_list}" "tar")"
    has_cmd gzip || cmbr_list="$(append_unique "${cmbr_list}" "gzip")"
  fi
  if [ "${IMP_OS}" = "linux" ] && ! has_usable_cc; then
    cmbr_list="$(append_unique "${cmbr_list}" "cc")"
  fi
  if ! has_ca_certs; then
    cmbr_list="$(append_unique "${cmbr_list}" "ca-certificates")"
  fi
  if ! has_cmd bash; then
    cmbr_list="$(append_unique "${cmbr_list}" "bash")"
  fi
  if [ "${IMP_OS}" = "linux" ] && ! has_libgcc; then
    cmbr_list="$(append_unique "${cmbr_list}" "libgcc")"
  fi
  printf '%s\n' "${cmbr_list}"
}

collect_missing_build_optional() {
  cmbo_list=""
  if ! has_cmd cmake; then
    cmbo_list="$(append_unique "${cmbo_list}" "cmake")"
  fi
  if ! has_cmd pkg-config; then
    cmbo_list="$(append_unique "${cmbo_list}" "pkg-config")"
  fi
  for cmbo_dep in $(collect_missing_optional); do
    cmbo_list="$(append_unique "${cmbo_list}" "${cmbo_dep}")"
  done
  printf '%s\n' "${cmbo_list}"
}

activate_cargo_env() {
  ace_home="${CARGO_HOME:-}"
  if [ -z "${ace_home}" ] && [ -n "${HOME:-}" ]; then
    ace_home="${HOME}/.cargo"
  fi
  if ! has_cmd cargo && [ -n "${ace_home}" ]; then
    if [ -f "${ace_home}/env" ]; then
      # shellcheck source=/dev/null
      . "${ace_home}/env"
    fi
    if ! has_cmd cargo && [ -x "${ace_home}/bin/cargo" ]; then
      PATH="${ace_home}/bin:${PATH}"
      export PATH
    fi
  fi
}

rustc_meets_msrv() {
  if ! has_cmd rustc; then
    return 0
  fi
  rmm_ver="$(rustc --version 2>/dev/null | sed -n 's/^rustc \([0-9][0-9]*\)\.\([0-9][0-9]*\)\..*/\1.\2/p' | head -n 1)"
  [ -n "${rmm_ver}" ] || return 0
  rmm_maj="${rmm_ver%%.*}"
  rmm_min="${rmm_ver#*.}"
  if [ "${rmm_maj}" -lt "${IMP_MIN_RUST_MAJOR}" ] || {
    [ "${rmm_maj}" -eq "${IMP_MIN_RUST_MAJOR}" ] && [ "${rmm_min}" -lt "${IMP_MIN_RUST_MINOR}" ]
  }; then
    printf '%s\n' "${rmm_ver}"
    return 1
  fi
  return 0
}

ensure_rust_toolchain() {
  ert_skip="$1"
  ert_cmd="curl --proto '=https' --tlsv1.2 -sSf ${IMP_RUSTUP_INIT_URL} | sh -s -- -y --no-modify-path"
  activate_cargo_env

  if ! has_cmd cargo; then
    if [ "${ert_skip}" = "0" ] && can_auto_install_deps && has_cmd curl; then
      log "Installing Rust toolchain (stable, >= ${IMP_MIN_RUST_MAJOR}.${IMP_MIN_RUST_MINOR}.0) via rustup (${IMP_RUSTUP_INIT_URL})..."
      ert_script="${IMP_TMP_DIR}/rustup-init.sh"
      curl --proto '=https' --tlsv1.2 -sSf -o "${ert_script}" "${IMP_RUSTUP_INIT_URL}" \
        || die "failed to download rustup installer. Install Rust from https://rustup.rs ('${ert_cmd}') and re-run."
      sh "${ert_script}" -y --no-modify-path --default-toolchain stable \
        || die "rustup installation failed. Install Rust from https://rustup.rs ('${ert_cmd}') and re-run."
      rm -f "${ert_script}"
      activate_cargo_env
      has_cmd cargo \
        || die "cargo was still not found after running rustup. Source '\$HOME/.cargo/env' (see https://rustup.rs) and re-run."
    elif [ "${ert_skip}" = "0" ] && ! can_auto_install_deps; then
      die "cargo was not found in PATH; running non-interactively without --yes. Install Rust from https://rustup.rs with: ${ert_cmd} (or re-run with --yes)."
    else
      die "cargo was not found in PATH. Install a Rust toolchain (cargo + rustc) from https://rustup.rs with: ${ert_cmd} and re-run with --head or --from-source."
    fi
  fi

  ert_old_ver=""
  if ! ert_old_ver="$(rustc_meets_msrv)"; then
    if [ "${ert_skip}" = "0" ] && has_cmd rustup && can_auto_install_deps; then
      log "rustc ${ert_old_ver} is older than ${IMP_MIN_RUST_MAJOR}.${IMP_MIN_RUST_MINOR}.0; installing rustup 'stable' toolchain..."
      rustup toolchain install stable --no-self-update \
        || die "failed to install Rust stable via rustup. Run 'rustup update stable' and re-run."
      RUSTUP_TOOLCHAIN="stable"
      export RUSTUP_TOOLCHAIN
      if ! ert_old_ver="$(rustc_meets_msrv)"; then
        die "rustc ${ert_old_ver} is still older than required minimum ${IMP_MIN_RUST_MAJOR}.${IMP_MIN_RUST_MINOR}.0. Run 'rustup update stable' and re-run."
      fi
    else
      die "rustc ${ert_old_ver} is older than required minimum ${IMP_MIN_RUST_MAJOR}.${IMP_MIN_RUST_MINOR}.0. Run 'rustup update stable' (see https://rustup.rs) and re-run (or pass --yes to install stable via rustup)."
    fi
  fi
}

ensure_c_compiler() {
  ecc_skip="$1"
  if has_usable_cc; then
    return 0
  fi
  ecc_bin="$(resolve_cc_bin)"
  if [ "${IMP_OS}" = "darwin" ]; then
    if [ "${ecc_skip}" = "0" ] && [ "${IMP_ASSUME_YES}" = "0" ] && [ -z "${CI:-}" ] \
      && has_interactive_tty && has_cmd xcode-select; then
      log "Xcode Command Line Tools are missing; launching 'xcode-select --install'..."
      xcode-select --install >/dev/null 2>&1 || true
      if has_usable_cc; then
        return 0
      fi
      die "Xcode Command Line Tools installation started. Complete the prompt (or run 'xcode-select --install') and re-run this installer."
    fi
    die "C compiler '${ecc_bin:-cc}' (Xcode Command Line Tools) was not found in PATH (required to compile bundled native dependencies). Run 'xcode-select --install' and re-run."
  fi
  die "C compiler '${ecc_bin:-cc}' was not found in PATH (required to compile bundled native dependencies). Install a C toolchain (e.g. build-essential on Debian/Ubuntu, gcc on Fedora/Arch, or build-base on Alpine) and re-run."
}

ensure_build_prerequisites() {
  ebp_local_src="$1"
  ebp_auth_token="$2"
  ebp_skip="$3"

  if [ "${ebp_skip}" = "1" ]; then
    log "Skipping package-manager prerequisite checks (IMP_SKIP_DEPS=1)."
    ensure_rust_toolchain 1
    ensure_c_compiler 1
    return 0
  fi

  activate_cargo_env
  if [ "${IMP_OS}" = "darwin" ]; then
    ensure_c_compiler 0
  fi

  ebp_need_git=0
  ebp_need_archive=0
  ebp_need_http=0
  ebp_need_curl=0
  if [ -z "${ebp_local_src}" ]; then
    if [ -n "${IMP_SOURCE_ARCHIVE_URL:-}" ]; then
      ebp_need_archive=1
      case "${IMP_SOURCE_ARCHIVE_URL}" in
        https://*) ebp_need_http=1 ;;
      esac
    elif [ -n "${ebp_auth_token}" ] && [ -z "${IMP_GIT_URL:-}" ] && ! has_usable_git; then
      # Keep authenticated tarball fallback working when git cannot be installed.
      ebp_need_archive=1
      ebp_need_curl=1
    else
      ebp_need_git=1
    fi
  fi
  if ! has_cmd cargo; then
    ebp_need_curl=1
  fi

  ebp_req="$(collect_missing_build_required "${ebp_need_git}" "${ebp_need_archive}" "${ebp_need_http}" "${ebp_need_curl}")"
  ebp_mgr="$(detect_pkg_manager)"
  if [ -n "${ebp_req}" ]; then
    ebp_batch="${ebp_req}"
    if ! has_cmd cmake; then
      ebp_batch="$(append_unique "${ebp_batch}" "cmake")"
    fi
    if ! has_cmd pkg-config; then
      ebp_batch="$(append_unique "${ebp_batch}" "pkg-config")"
    fi
    install_required_deps "${ebp_mgr}" "${ebp_batch}"
    ebp_still="$(collect_missing_build_required "${ebp_need_git}" "${ebp_need_archive}" "${ebp_need_http}" "${ebp_need_curl}")"
    if [ -n "${ebp_still}" ]; then
      die "required build prerequisites are still missing after installation: ${ebp_still}"
    fi
  fi

  ebp_opt="$(collect_missing_build_optional)"
  if [ -n "${ebp_opt}" ]; then
    install_optional_deps "${ebp_mgr}" "${ebp_opt}"
  elif [ -z "${ebp_req}" ]; then
    log "All host build & runtime prerequisites are present (SQLite and rustls are bundled in imp)."
  fi

  ensure_rust_toolchain 0
  ensure_c_compiler 0
}

# Downloads a URL to a destination path.
# Returns 0 on success, 22 on 404 / missing file, 1 on other errors.
fetch_url() {
  fu_url="$1"
  fu_out="$2"

  case "${fu_url}" in
    file://localhost/*)
      fu_path="/${fu_url#file://localhost/}"
      if [ -f "${fu_path}" ]; then
        cp "${fu_path}" "${fu_out}"
        return 0
      fi
      return 22
      ;;
    file:///*)
      fu_path="/${fu_url#file:///}"
      if [ -f "${fu_path}" ]; then
        cp "${fu_path}" "${fu_out}"
        return 0
      fi
      return 22
      ;;
    file://*)
      warn "Unsupported non-local file URL: ${fu_url}"
      return 1
      ;;
    https://*|http://*)
      ;;
    *)
      warn "Unsupported URL scheme: ${fu_url}"
      return 1
      ;;
  esac

  if has_cmd curl; then
    fu_err="${IMP_TMP_DIR}/fetch.err"
    fu_rc=0
    fu_code="$(curl -sSL -o "${fu_out}" -w '%{http_code}' "${fu_url}" 2>"${fu_err}")" || fu_rc=$?
    if [ "${fu_code}" = "404" ]; then
      return 22
    fi
    if [ "${fu_rc}" -eq 0 ]; then
      case "${fu_code}" in
        2[0-9][0-9]) return 0 ;;
      esac
    fi
    if [ -s "${fu_err}" ]; then
      warn "curl failed for ${fu_url}: $(head -n 1 "${fu_err}")"
    elif [ -n "${fu_code}" ] && [ "${fu_code}" != "000" ]; then
      warn "HTTP ${fu_code} while fetching ${fu_url}"
    fi
    return 1
  fi

  if has_cmd wget; then
    fu_err="${IMP_TMP_DIR}/fetch.err"
    if wget -q -S -O "${fu_out}" "${fu_url}" 2>"${fu_err}"; then
      return 0
    fi
    if grep -Eq 'HTTP/[0-9.]+[[:space:]]+404([[:space:]]|$)' "${fu_err}"; then
      return 22
    fi
    if [ -s "${fu_err}" ]; then
      warn "wget failed for ${fu_url}: $(tail -n 1 "${fu_err}")"
    fi
    return 1
  fi

  die "neither curl nor wget is available"
}

validate_github_token() {
  case "$1" in
    ""|*[!A-Za-z0-9._~+/=-]*)
      die "GITHUB_TOKEN/GH_TOKEN contains unexpected characters"
      ;;
  esac
}

write_curl_auth_config() {
  wcac_token="$1"
  wcac_path="$2"
  validate_github_token "${wcac_token}"
  (
    umask 077
    printf 'header = "Authorization: Bearer %s"\n' "${wcac_token}" > "${wcac_path}"
  )
  chmod 600 "${wcac_path}"
}

die_no_release() {
  dnr_ver="$1"
  dnr_repo_url="https://github.com/${IMP_REPO}"
  if [ "${dnr_ver}" = "latest" ]; then
    die "no published Impromptu release was found (releases are published on vX.Y.Z tags or via ${dnr_repo_url}/actions -> Release -> Run workflow). Install from ${IMP_DEFAULT_BRANCH} HEAD with --head (e.g. '... | sh -s -- --head'), build from source with --from-source, install a specific tag with IMP_VERSION=vX.Y.Z, or set GITHUB_TOKEN/GH_TOKEN if the repository is private."
  fi
  die "release '${dnr_ver}' was not found (releases are published on vX.Y.Z tags or via ${dnr_repo_url}/actions -> Release -> Run workflow). Verify the tag exists and is published (not a draft), pass --from-source to build with Cargo, or set GITHUB_TOKEN/GH_TOKEN if the repository is private."
}

json_extract_string_field() {
  jes_file="$1"
  jes_key="$2"
  tr -d '\r\n' < "${jes_file}" | awk -v key="${jes_key}" '
    {
      pat = "\"" key "\"[[:space:]]*:[[:space:]]*\"[^\"]+\""
      if (match($0, pat)) {
        s = substr($0, RSTART, RLENGTH)
        sub("^" "\"" key "\"[[:space:]]*:[[:space:]]*\"", "", s)
        sub(/"$/, "", s)
        print s
        exit 0
      }
    }
  '
}

json_extract_tag_name() {
  json_extract_string_field "$1" "tag_name"
}

json_extract_asset_url() {
  jea_file="$1"
  jea_name="$2"
  tr -d '\r\n' < "${jea_file}" \
    | sed 's/"uploader"[[:space:]]*:[[:space:]]*{[^}]*}//g' \
    | tr '{' '\n' | awk -v want="${jea_name}" '
    {
      if (index($0, "/releases/assets/") == 0) next
      name = ""
      url = ""
      if (match($0, /"name"[[:space:]]*:[[:space:]]*"[^"]+"/)) {
        s = substr($0, RSTART, RLENGTH)
        sub(/^"name"[[:space:]]*:[[:space:]]*"/, "", s)
        sub(/"$/, "", s)
        name = s
      }
      if (match($0, /"url"[[:space:]]*:[[:space:]]*"https:\/\/api\.github\.com\/repos\/[^"]+\/releases\/assets\/[0-9]+"/)) {
        u = substr($0, RSTART, RLENGTH)
        sub(/^"url"[[:space:]]*:[[:space:]]*"/, "", u)
        sub(/"$/, "", u)
        url = u
      }
      if (name == want && url != "") {
        print url
        exit 0
      }
    }
  '
}

gh_api_download_asset() {
  gada_cfg="$1"
  gada_url="$2"
  gada_out="$3"
  gada_accept="${4:-application/octet-stream}"
  gada_hdr="${IMP_TMP_DIR}/gh_asset.hdr"
  gada_err="${IMP_TMP_DIR}/gh_asset.err"
  : > "${gada_hdr}"
  gada_rc=0
  gada_code="$(curl -sS --config "${gada_cfg}" \
    -H "Accept: ${gada_accept}" \
    -H 'X-GitHub-Api-Version: 2022-11-28' \
    -D "${gada_hdr}" -o "${gada_out}" -w '%{http_code}' \
    "${gada_url}" 2>"${gada_err}")" || gada_rc=$?

  if [ "${gada_rc}" -ne 0 ]; then
    die "failed to download release asset from ${gada_url}: $(head -n 1 "${gada_err}" 2>/dev/null || true)"
  fi
  case "${gada_code}" in
    200)
      return 0
      ;;
    301|302|303|307|308)
      gada_loc="$(tr -d '\r' < "${gada_hdr}" | awk 'tolower($1) == "location:" { sub(/^[^:]*:[[:space:]]*/, ""); print; exit }')"
      case "${gada_loc}" in
        https://*)
          # Fetch the signed storage redirect without forwarding the GitHub token.
          if ! curl -fsSL -o "${gada_out}" "${gada_loc}" 2>"${gada_err}"; then
            die "failed to download redirected release asset: $(head -n 1 "${gada_err}" 2>/dev/null || true)"
          fi
          return 0
          ;;
        *)
          die "refusing non-HTTPS redirect while downloading release asset"
          ;;
      esac
      ;;
    401|403)
      die "GitHub API returned HTTP ${gada_code} while downloading release asset; check GITHUB_TOKEN/GH_TOKEN permissions."
      ;;
    404)
      return 22
      ;;
    *)
      die "GitHub API returned HTTP ${gada_code} while downloading release asset"
      ;;
  esac
}

download_release_via_github_api() {
  drg_req_ver="$1"
  drg_token="$2"
  drg_sums_out="$3"
  drg_cfg="${IMP_TMP_DIR}/curl_auth.cfg"
  drg_meta="${IMP_TMP_DIR}/release.json"
  drg_err="${IMP_TMP_DIR}/gh_meta.err"

  write_curl_auth_config "${drg_token}" "${drg_cfg}"

  if [ "${drg_req_ver}" = "latest" ]; then
    drg_meta_url="${IMP_GITHUB_API_BASE}/releases/latest"
  else
    drg_meta_url="${IMP_GITHUB_API_BASE}/releases/tags/${drg_req_ver}"
  fi

  drg_rc=0
  drg_code="$(curl -sS --config "${drg_cfg}" \
    -H 'Accept: application/vnd.github+json' \
    -H 'X-GitHub-Api-Version: 2022-11-28' \
    -o "${drg_meta}" -w '%{http_code}' \
    "${drg_meta_url}" 2>"${drg_err}")" || drg_rc=$?

  if [ "${drg_code}" = "404" ]; then
    die_no_release "${drg_req_ver}"
  fi
  if [ "${drg_code}" = "401" ] || [ "${drg_code}" = "403" ]; then
    die "GitHub API returned HTTP ${drg_code} for ${drg_meta_url}; check GITHUB_TOKEN/GH_TOKEN permissions."
  fi
  if [ "${drg_rc}" -ne 0 ] || [ "${drg_code}" != "200" ]; then
    die "failed to query GitHub release metadata (HTTP ${drg_code}): $(head -n 1 "${drg_err}" 2>/dev/null || true)"
  fi

  if [ "${drg_req_ver}" = "latest" ]; then
    drg_tag="$(json_extract_tag_name "${drg_meta}")"
    [ -n "${drg_tag}" ] || die "could not parse tag_name from GitHub release metadata"
    IMP_RESOLVED_VERSION="$(normalize_version "${drg_tag}")"
  else
    IMP_RESOLVED_VERSION="${drg_req_ver}"
  fi

  IMP_PKG_NAME="imp-${IMP_RESOLVED_VERSION}-${IMP_TARGET}"
  IMP_ARCHIVE_NAME="${IMP_PKG_NAME}.tar.gz"
  IMP_ARCHIVE_PATH="${IMP_TMP_DIR}/${IMP_ARCHIVE_NAME}"

  drg_sums_url="$(json_extract_asset_url "${drg_meta}" "SHA256SUMS")"
  [ -n "${drg_sums_url}" ] || die "release ${IMP_RESOLVED_VERSION} is missing SHA256SUMS asset"
  drg_arch_url="$(json_extract_asset_url "${drg_meta}" "${IMP_ARCHIVE_NAME}")"
  [ -n "${drg_arch_url}" ] || die "release ${IMP_RESOLVED_VERSION} does not include ${IMP_ARCHIVE_NAME}"

  log "Downloading ${IMP_ARCHIVE_NAME} and SHA256SUMS via GitHub API..."
  gh_api_download_asset "${drg_cfg}" "${drg_sums_url}" "${drg_sums_out}" \
    || die "failed to download SHA256SUMS for ${IMP_RESOLVED_VERSION}"
  gh_api_download_asset "${drg_cfg}" "${drg_arch_url}" "${IMP_ARCHIVE_PATH}" \
    || die "failed to download ${IMP_ARCHIVE_NAME}"
}

resolve_version_from_sums() {
  rvfs_sums="$1"
  rvfs_target="$2"
  rvfs_suffix="-${rvfs_target}.tar.gz"
  rvfs_matches="$(tr -d '\r' < "${rvfs_sums}" | awk -v suf="${rvfs_suffix}" '
    NF >= 2 {
      f = $2
      sub(/^\*/, "", f)
      if (substr(f, 1, 4) == "imp-" && length(f) > 4 + length(suf) && substr(f, length(f) - length(suf) + 1) == suf) {
        print substr(f, 5, length(f) - 4 - length(suf))
      }
    }
  ')"
  if [ -z "${rvfs_matches}" ]; then
    die "SHA256SUMS does not list an archive for target ${rvfs_target}"
  fi
  rvfs_count="$(printf '%s\n' "${rvfs_matches}" | wc -l | tr -d '[:space:]')"
  if [ "${rvfs_count}" != "1" ]; then
    die "SHA256SUMS lists multiple archives for target ${rvfs_target}"
  fi
  normalize_version "${rvfs_matches}"
}

download_release_via_base_url() {
  drb_base="$1"
  drb_req_ver="$2"
  drb_sums_out="$3"

  if [ "${drb_req_ver}" = "latest" ]; then
    drb_prefix="${drb_base}/latest/download"
  else
    drb_prefix="${drb_base}/download/${drb_req_ver}"
  fi

  drb_rc=0
  fetch_url "${drb_prefix}/SHA256SUMS" "${drb_sums_out}" || drb_rc=$?
  if [ "${drb_rc}" -eq 22 ]; then
    die_no_release "${drb_req_ver}"
  elif [ "${drb_rc}" -ne 0 ]; then
    die "failed to download ${drb_prefix}/SHA256SUMS"
  fi

  if [ "${drb_req_ver}" = "latest" ]; then
    IMP_RESOLVED_VERSION="$(resolve_version_from_sums "${drb_sums_out}" "${IMP_TARGET}")"
  else
    IMP_RESOLVED_VERSION="${drb_req_ver}"
  fi

  IMP_PKG_NAME="imp-${IMP_RESOLVED_VERSION}-${IMP_TARGET}"
  IMP_ARCHIVE_NAME="${IMP_PKG_NAME}.tar.gz"
  IMP_ARCHIVE_PATH="${IMP_TMP_DIR}/${IMP_ARCHIVE_NAME}"

  # Pin the archive fetch to the resolved version so a concurrent release cannot
  # race between SHA256SUMS and the tarball download.
  drb_arch_url="${drb_base}/download/${IMP_RESOLVED_VERSION}/${IMP_ARCHIVE_NAME}"
  log "Downloading ${IMP_ARCHIVE_NAME}..."
  drb_rc=0
  fetch_url "${drb_arch_url}" "${IMP_ARCHIVE_PATH}" || drb_rc=$?
  if [ "${drb_rc}" -eq 22 ]; then
    die "release archive not found: ${drb_arch_url}"
  elif [ "${drb_rc}" -ne 0 ]; then
    die "failed to download ${drb_arch_url}"
  fi
}

compute_sha256() {
  cs_file="$1"
  if has_cmd sha256sum; then
    sha256sum "${cs_file}" | awk '{print $1}' | tr 'A-F' 'a-f'
  elif has_cmd shasum; then
    shasum -a 256 "${cs_file}" | awk '{print $1}' | tr 'A-F' 'a-f'
  else
    die "neither sha256sum nor shasum is available to verify SHA256SUMS"
  fi
}

verify_checksum() {
  vc_sums="$1"
  vc_name="$2"
  vc_file="$3"

  vc_matches="$(tr -d '\r' < "${vc_sums}" | awk -v want="${vc_name}" '
    NF >= 2 {
      f = $2
      sub(/^\*/, "", f)
      if (f == want) print $1
    }
  ')"
  if [ -z "${vc_matches}" ]; then
    die "SHA256SUMS has no entry for ${vc_name}"
  fi
  vc_count="$(printf '%s\n' "${vc_matches}" | wc -l | tr -d '[:space:]')"
  if [ "${vc_count}" != "1" ]; then
    die "SHA256SUMS contains duplicate entries for ${vc_name}"
  fi
  vc_expected="$(printf '%s' "${vc_matches}" | tr 'A-F' 'a-f')"
  if ! printf '%s\n' "${vc_expected}" | LC_ALL=C grep -Eq '^[0-9a-f]{64}$'; then
    die "SHA256SUMS contains a malformed SHA-256 digest for ${vc_name}"
  fi
  vc_actual="$(compute_sha256 "${vc_file}")"
  if [ "${vc_actual}" != "${vc_expected}" ]; then
    die "SHA-256 checksum mismatch for ${vc_name} (expected ${vc_expected}, got ${vc_actual}); aborting install."
  fi
  log "Verified SHA-256 checksum for ${vc_name}."
}

stage_and_install_bin() {
  sib_src="$1"
  sib_install_dir="$2"
  sib_origin="$3"

  if [ -L "${sib_src}" ] || [ ! -f "${sib_src}" ]; then
    die "${sib_origin} binary is missing or not a regular file (symlinks rejected): ${sib_src}"
  fi
  if ! mkdir -p "${sib_install_dir}"; then
    die "could not create install directory ${sib_install_dir}"
  fi
  # Stage on the same filesystem as the destination so `mv -f` is an atomic
  # rename(2) and never mutates a running `imp` inode in place.
  IMP_STAGED_BIN="$(mktemp "${sib_install_dir}/.imp.tmp.XXXXXX")" \
    || die "could not create temporary file in ${sib_install_dir} (check permissions)"
  cp "${sib_src}" "${IMP_STAGED_BIN}"
  chmod 0755 "${IMP_STAGED_BIN}"

  # Verify the new binary executes before replacing any existing installation.
  sib_ver_err="${IMP_TMP_DIR}/version.err"
  if ! "${IMP_STAGED_BIN}" --version >/dev/null 2>"${sib_ver_err}"; then
    sib_detail="$(head -n 1 "${sib_ver_err}" 2>/dev/null || true)"
    die "${sib_origin} imp binary failed to execute (${sib_detail:-non-zero exit}); existing installation left untouched."
  fi

  sib_dest="${sib_install_dir}/imp"
  mv -f "${IMP_STAGED_BIN}" "${sib_dest}"
  IMP_STAGED_BIN=""

  if ! IMP_INSTALLED_VERSION="$("${sib_dest}" --version 2>"${sib_ver_err}")"; then
    sib_detail="$(head -n 1 "${sib_ver_err}" 2>/dev/null || true)"
    die "post-install check '${sib_dest} --version' failed (${sib_detail:-non-zero exit})"
  fi
}

extract_and_install() {
  eai_archive="$1"
  eai_pkg="$2"
  eai_install_dir="$3"
  eai_tar="${IMP_TMP_DIR}/archive.tar"
  eai_extract="${IMP_TMP_DIR}/extract"
  eai_member="${eai_pkg}/bin/imp"

  mkdir -p "${eai_extract}"
  if ! gzip -dc "${eai_archive}" > "${eai_tar}"; then
    die "failed to decompress ${eai_archive}"
  fi
  if ! (cd "${eai_extract}" && tar -xf "${eai_tar}" "${eai_member}"); then
    die "failed to extract ${eai_member} from release archive"
  fi
  eai_src="${eai_extract}/${eai_member}"
  if [ -L "${eai_src}" ] || [ ! -f "${eai_src}" ]; then
    die "extracted ${eai_member} is missing or not a regular file (symlinks rejected)"
  fi
  stage_and_install_bin "${eai_src}" "${eai_install_dir}" "downloaded"
}

validate_port() {
  vp_raw="$1"
  case "${vp_raw}" in
    ""|0*|*[!0-9]*)
      die "invalid port '${vp_raw}' (expected an integer between 1 and 65535)"
      ;;
  esac
  if [ "${vp_raw}" -lt 1 ] || [ "${vp_raw}" -gt 65535 ]; then
    die "invalid port '${vp_raw}' (expected an integer between 1 and 65535)"
  fi
  printf '%s\n' "${vp_raw}"
}

is_impromptu_source_dir() {
  iisd_dir="$1"
  [ -n "${iisd_dir}" ] \
    && [ -f "${iisd_dir}/Cargo.toml" ] \
    && [ -f "${iisd_dir}/imp/Cargo.toml" ] \
    && grep -Eq '^name[[:space:]]*=[[:space:]]*"impromptu"' "${iisd_dir}/imp/Cargo.toml"
}

detect_local_source_dir() {
  if [ -n "${IMP_SOURCE_DIR:-}" ]; then
    is_impromptu_source_dir "${IMP_SOURCE_DIR}" \
      || die "IMP_SOURCE_DIR '${IMP_SOURCE_DIR}' is not an Impromptu workspace (missing Cargo.toml + imp/Cargo.toml)"
    (cd "${IMP_SOURCE_DIR}" && pwd)
    return 0
  fi
  case "${IMP_INVOKED_AS}" in
    */*)
      dls_dir="$(dirname "${IMP_INVOKED_AS}")"
      if [ -d "${dls_dir}" ]; then
        dls_abs="$(if cd "${dls_dir}" 2>/dev/null; then pwd; fi)"
        if is_impromptu_source_dir "${dls_abs}"; then
          printf '%s\n' "${dls_abs}"
          return 0
        fi
        dls_parent="$(if cd "${dls_dir}/.." 2>/dev/null; then pwd; fi)"
        if is_impromptu_source_dir "${dls_parent}"; then
          printf '%s\n' "${dls_parent}"
          return 0
        fi
      fi
      ;;
  esac
  printf '\n'
}

extract_source_tarball() {
  est_tar="$1"
  est_dest="$2"
  est_unpack="${IMP_TMP_DIR}/src_unpack"

  has_cmd tar || die "tar is required to extract source archive ${est_tar}"
  has_cmd gzip || die "gzip is required to extract source archive ${est_tar}"

  est_list="${IMP_TMP_DIR}/src_tar.list"
  tar -tzf "${est_tar}" > "${est_list}" \
    || die "downloaded source archive is not a valid .tar.gz archive"
  if awk '/^\// || /(^|\/)\.\.(\/|$)/ { found=1; exit } END { exit(found ? 0 : 1) }' "${est_list}"; then
    die "refusing to extract source archive containing unsafe paths"
  fi

  rm -rf "${est_unpack}" "${est_dest}"
  mkdir -p "${est_unpack}"
  tar -xzf "${est_tar}" -C "${est_unpack}" \
    || die "failed to extract source archive"

  if is_impromptu_source_dir "${est_unpack}"; then
    mv "${est_unpack}" "${est_dest}"
    return 0
  fi

  est_root=""
  for est_entry in "${est_unpack}"/*; do
    [ -e "${est_entry}" ] || [ -L "${est_entry}" ] || continue
    [ ! -L "${est_entry}" ] || die "refusing symlinked top-level directory in source archive"
    [ -d "${est_entry}" ] || continue
    if [ -n "${est_root}" ]; then
      die "source archive contains multiple top-level directories"
    fi
    est_root="${est_entry}"
  done

  if [ -z "${est_root}" ] || ! is_impromptu_source_dir "${est_root}"; then
    die "extracted source archive does not contain Cargo.toml and imp/Cargo.toml"
  fi
  mv "${est_root}" "${est_dest}"
  rm -rf "${est_unpack}"
}

fetch_remote_source() {
  frs_dest="$1"
  frs_version="$2"
  frs_auth_token="$3"
  frs_archive_url="${IMP_SOURCE_ARCHIVE_URL:-}"
  frs_git_url="${IMP_GIT_URL:-}"

  if [ "${frs_version}" = "latest" ]; then
    frs_ref="${IMP_DEFAULT_BRANCH}"
    frs_is_tag=0
  else
    frs_ref="${frs_version}"
    frs_is_tag=1
  fi

  if [ -n "${frs_archive_url}" ]; then
    case "${frs_archive_url}" in
      https://*|file://*) ;;
      *) die "unsupported IMP_SOURCE_ARCHIVE_URL '${frs_archive_url}' (expected https:// or file://)" ;;
    esac
    frs_tar="${IMP_TMP_DIR}/source.tar.gz"
    log "Downloading Impromptu source archive (${frs_archive_url})..."
    fetch_url "${frs_archive_url}" "${frs_tar}" \
      || die "failed to download source archive from ${frs_archive_url}"
    extract_source_tarball "${frs_tar}" "${frs_dest}"
    return 0
  fi

  if [ -n "${frs_git_url}" ]; then
    case "${frs_git_url}" in
      https://*|file://*) ;;
      *) die "unsupported IMP_GIT_URL '${frs_git_url}' (expected https:// or file://)" ;;
    esac
    if ! has_usable_git; then
      die "git is required to clone ${frs_git_url} (or set IMP_SOURCE_ARCHIVE_URL to a .tar.gz source archive)."
    fi
    log "Cloning ${frs_git_url} (${frs_ref})..."
    GIT_TERMINAL_PROMPT=0 git clone --depth 1 --branch "${frs_ref}" "${frs_git_url}" "${frs_dest}" \
      || die "git clone failed for ${frs_git_url} (ref ${frs_ref})"
    is_impromptu_source_dir "${frs_dest}" \
      || die "cloned repository does not contain Cargo.toml and imp/Cargo.toml"
    return 0
  fi

  # Authenticated fetch against the default GitHub repo: use 0600 curl config
  # (never putting GITHUB_TOKEN/GH_TOKEN in argv or forwarding it across 302 redirects).
  if [ -n "${frs_auth_token}" ]; then
    has_cmd curl || die "curl is required for authenticated GitHub source downloads"
    frs_cfg="${IMP_TMP_DIR}/gh_src_auth.cfg"
    frs_tar="${IMP_TMP_DIR}/source.tar.gz"
    frs_api_url="https://api.github.com/repos/${IMP_REPO}/tarball/${frs_ref}"
    write_curl_auth_config "${frs_auth_token}" "${frs_cfg}"
    log "Downloading ${IMP_REPO}@${frs_ref} source tarball via GitHub API..."
    frs_rc=0
    gh_api_download_asset "${frs_cfg}" "${frs_api_url}" "${frs_tar}" "application/vnd.github+json" \
      || frs_rc=$?
    rm -f "${frs_cfg}"
    if [ "${frs_rc}" -ne 0 ]; then
      die "source ref '${frs_ref}' was not found on ${IMP_REPO}; verify the ref exists and check GITHUB_TOKEN/GH_TOKEN permissions."
    fi
    extract_source_tarball "${frs_tar}" "${frs_dest}"
    return 0
  fi

  if has_usable_git; then
    log "Cloning ${IMP_DEFAULT_GIT_URL} (${frs_ref})..."
    GIT_TERMINAL_PROMPT=0 git clone --depth 1 --branch "${frs_ref}" "${IMP_DEFAULT_GIT_URL}" "${frs_dest}" \
      || die "git clone failed for ${IMP_DEFAULT_GIT_URL} (ref ${frs_ref}). Set GITHUB_TOKEN/GH_TOKEN if the repository is private."
    is_impromptu_source_dir "${frs_dest}" \
      || die "cloned repository does not contain Cargo.toml and imp/Cargo.toml"
    return 0
  fi

  frs_tar="${IMP_TMP_DIR}/source.tar.gz"
  if [ "${frs_is_tag}" = "1" ]; then
    frs_tar_url="https://github.com/${IMP_REPO}/archive/refs/tags/${frs_ref}.tar.gz"
  else
    frs_tar_url="https://github.com/${IMP_REPO}/archive/refs/heads/${frs_ref}.tar.gz"
  fi
  log "Downloading ${IMP_REPO}@${frs_ref} source archive..."
  fetch_url "${frs_tar_url}" "${frs_tar}" \
    || die "failed to download ${frs_tar_url} (install git or set GITHUB_TOKEN/GH_TOKEN if the repository is private)"
  extract_source_tarball "${frs_tar}" "${frs_dest}"
}

validate_git_url() {
  vgu_url="$1"
  case "${vgu_url}" in
    https://*)
      vgu_rest="${vgu_url#https://}"
      vgu_auth="${vgu_rest%%/*}"
      case "${vgu_auth}" in
        ""|*@*)
          die "IMP_GIT_URL must include a host and must not embed credentials (use GITHUB_TOKEN/GH_TOKEN instead)"
          ;;
      esac
      ;;
    file:///*|file://localhost/*)
      ;;
    *)
      die "unsupported IMP_GIT_URL '${vgu_url}' (expected https:// or local file://)"
      ;;
  esac
}

is_safe_metadata_git_url() {
  case "$1" in
    ""|*[[:space:]]*|*'?'*|*'#'*|*\\*) return 1 ;;
    https://*)
      ism_rest="${1#https://}"
      ism_auth="${ism_rest%%/*}"
      case "${ism_auth}" in
        ""|*@*) return 1 ;;
      esac
      return 0
      ;;
    file:///*|file://localhost/*) return 0 ;;
    *) return 1 ;;
  esac
}

normalize_git_url() {
  ngu_val="$(strip_trailing_slashes "$1")"
  case "${ngu_val}" in
    *.git) ngu_val="${ngu_val%.git}" ;;
  esac
  printf '%s\n' "${ngu_val}"
}

is_dir_empty() {
  ide_dir="$1"
  for ide_entry in "${ide_dir}"/* "${ide_dir}"/.[!.]* "${ide_dir}"/..?*; do
    if [ -e "${ide_entry}" ] || [ -L "${ide_entry}" ]; then
      return 1
    fi
  done
  return 0
}

run_git_with_auth() {
  rgwa_token="$1"
  shift
  if [ -z "${rgwa_token}" ]; then
    GIT_TERMINAL_PROMPT=0 git "$@"
    return $?
  fi
  validate_github_token "${rgwa_token}"
  rgwa_tok_file="${IMP_TMP_DIR}/gh_git.tok"
  rgwa_askpass="${IMP_TMP_DIR}/gh_askpass.sh"
  (
    umask 077
    printf '%s\n' "${rgwa_token}" > "${rgwa_tok_file}"
    cat > "${rgwa_askpass}" <<'EOF'
#!/bin/sh
case "${1:-}" in
  *Username*|*username*) printf 'x-access-token\n' ;;
  *) cat "${IMP_GH_TOK_FILE}" ;;
esac
EOF
  )
  chmod 600 "${rgwa_tok_file}"
  chmod 700 "${rgwa_askpass}"
  rgwa_rc=0
  GIT_TERMINAL_PROMPT=0 GIT_ASKPASS="${rgwa_askpass}" IMP_GH_TOK_FILE="${rgwa_tok_file}" \
    git -c credential.helper= "$@" || rgwa_rc=$?
  rm -f "${rgwa_tok_file}" "${rgwa_askpass}"
  return "${rgwa_rc}"
}

sync_head_checkout() {
  shc_dir="$(strip_trailing_slashes "$1")"
  shc_url="$2"
  shc_branch="$3"
  shc_token="$4"

  validate_git_url "${shc_url}"
  if [ -L "${shc_dir}" ]; then
    die "managed source path ${shc_dir} is a symlink; pass a regular directory via --src-dir."
  fi

  if [ -e "${shc_dir}" ]; then
    if [ ! -d "${shc_dir}" ]; then
      die "managed source path ${shc_dir} exists and is not a directory."
    fi
    if [ -e "${shc_dir}/.git" ]; then
      if ! git -C "${shc_dir}" rev-parse --is-inside-work-tree >/dev/null 2>&1; then
        die "managed source path ${shc_dir} is not a valid git working tree."
      fi
      shc_origin="$(git -C "${shc_dir}" remote get-url origin 2>/dev/null || true)"
      if [ -z "${shc_origin}" ] || [ "$(normalize_git_url "${shc_origin}")" != "$(normalize_git_url "${shc_url}")" ]; then
        die "managed checkout ${shc_dir} has origin '${shc_origin:-<none>}', expected '${shc_url}'. Pass --src-dir <DIR> (or IMP_GIT_URL) to avoid updating an unrelated repository."
      fi
      shc_status="$(git -C "${shc_dir}" status --porcelain 2>&1)" \
        || die "failed to inspect git status in ${shc_dir}"
      if [ -n "${shc_status}" ]; then
        die "managed checkout ${shc_dir} has uncommitted or untracked changes; refusing to overwrite local edits. Commit, stash, or clean your changes in ${shc_dir} (or pass a different --src-dir) and re-run."
      fi
      log "Updating managed Impromptu checkout in ${shc_dir} (origin/${shc_branch})..."
      run_git_with_auth "${shc_token}" -C "${shc_dir}" fetch origin "${shc_branch}" \
        || die "git fetch failed in ${shc_dir} (origin/${shc_branch}). Set GITHUB_TOKEN/GH_TOKEN if the repository is private."
      if git -C "${shc_dir}" show-ref --verify --quiet "refs/heads/${shc_branch}"; then
        git -C "${shc_dir}" checkout -q "${shc_branch}" \
          || die "git checkout ${shc_branch} failed in ${shc_dir}; resolve any local git state and re-run."
      else
        git -C "${shc_dir}" checkout -q -b "${shc_branch}" --track "origin/${shc_branch}" \
          || die "git checkout -b ${shc_branch} origin/${shc_branch} failed in ${shc_dir}; resolve any local git state and re-run."
      fi
      run_git_with_auth "${shc_token}" -C "${shc_dir}" pull --ff-only origin "${shc_branch}" \
        || die "git pull --ff-only failed in ${shc_dir}: local '${shc_branch}' could not fast-forward to origin/${shc_branch}. Refusing to reset local commits; reconcile ${shc_dir} manually (or pass a different --src-dir) and re-run."
      is_impromptu_source_dir "${shc_dir}" \
        || die "checkout ${shc_dir} does not contain Cargo.toml and imp/Cargo.toml"
      return 0
    fi
    if ! is_dir_empty "${shc_dir}"; then
      die "managed source directory ${shc_dir} already exists and is not a git checkout; refusing to overwrite it. Choose another path with --src-dir <DIR>."
    fi
  fi

  shc_parent="$(dirname "${shc_dir}")"
  mkdir -p "${shc_parent}" || die "could not create parent directory ${shc_parent}"
  IMP_STAGED_SRC="$(mktemp -d "${shc_parent}/.impromptu-src.tmp.XXXXXX")" \
    || die "could not create staging directory in ${shc_parent}"
  log "Cloning ${shc_url} (${shc_branch}) into ${shc_dir}..."
  run_git_with_auth "${shc_token}" clone --branch "${shc_branch}" -- "${shc_url}" "${IMP_STAGED_SRC}" \
    || die "git clone failed for ${shc_url} (ref ${shc_branch}). Set GITHUB_TOKEN/GH_TOKEN if the repository is private."
  is_impromptu_source_dir "${IMP_STAGED_SRC}" \
    || die "cloned repository does not contain Cargo.toml and imp/Cargo.toml"
  if [ -d "${shc_dir}" ]; then
    is_dir_empty "${shc_dir}" \
      || die "managed source directory ${shc_dir} became non-empty during clone; aborting."
    rm -r "${shc_dir}"
  fi
  mv "${IMP_STAGED_SRC}" "${shc_dir}" \
    || die "could not move cloned checkout into ${shc_dir}"
  IMP_STAGED_SRC=""
}

# Returns epoch tenths of a second when `date` is available (GNU `+%s.%N` or
# BSD/macOS `+%s` fallback), or empty string when `date` is absent from PATH.
now_tenths() {
  if ! has_cmd date; then
    return 0
  fi
  nt_raw="$(date '+%s.%N' 2>/dev/null || true)"
  nt_sec="${nt_raw%%.*}"
  case "${nt_sec}" in
    ''|*[!0-9]*) return 0 ;;
  esac
  nt_d="0"
  case "${nt_raw}" in
    *.*)
      nt_frac="${nt_raw#*.}"
      nt_rest="${nt_frac#?}"
      nt_first="${nt_frac%"${nt_rest}"}"
      case "${nt_first}" in
        [0-9]) nt_d="${nt_first}" ;;
      esac
      ;;
  esac
  printf '%s%s\n' "${nt_sec}" "${nt_d}"
}

format_elapsed_tenths() {
  fet_t="$1"
  fet_secs=$((fet_t / 10))
  fet_d=$((fet_t % 10))
  if [ "${fet_secs}" -lt 60 ]; then
    printf '%d.%ds\n' "${fet_secs}" "${fet_d}"
  elif [ "${fet_secs}" -lt 3600 ]; then
    printf '%dm %02d.%ds\n' "$((fet_secs / 60))" "$((fet_secs % 60))" "${fet_d}"
  else
    printf '%dh %02dm %02d.%ds\n' \
      "$((fet_secs / 3600))" "$(((fet_secs % 3600) / 60))" "$((fet_secs % 60))" "${fet_d}"
  fi
}

elapsed_since_fmt() {
  esf_start="$1"
  [ -n "${esf_start}" ] || return 0
  esf_end="$(now_tenths)"
  [ -n "${esf_end}" ] || return 0
  if [ "${esf_end}" -le "${esf_start}" ]; then
    format_elapsed_tenths 0
  else
    format_elapsed_tenths "$((esf_end - esf_start))"
  fi
}

# Formats a byte count using decimal SI units matching `imp upgrade`.
format_bytes_human() {
  fbh_bytes="$1"
  case "${fbh_bytes}" in
    ''|*[!0-9]*) return 0 ;;
  esac
  if [ "${fbh_bytes}" -lt 1000 ]; then
    printf '%d B\n' "${fbh_bytes}"
    return 0
  fi
  fbh_kb=$(((fbh_bytes + 50) / 100))
  if [ "${fbh_kb}" -lt 10000 ]; then
    printf '%d.%d KB\n' "$((fbh_kb / 10))" "$((fbh_kb % 10))"
    return 0
  fi
  fbh_mb=$(((fbh_bytes + 50000) / 100000))
  if [ "${fbh_mb}" -lt 10000 ]; then
    printf '%d.%d MB\n' "$((fbh_mb / 10))" "$((fbh_mb % 10))"
    return 0
  fi
  fbh_gb=$(((fbh_bytes + 50000000) / 100000000))
  printf '%d.%d GB\n' "$((fbh_gb / 10))" "$((fbh_gb % 10))"
}

append_step_summary() {
  aps_list="$1"
  aps_item="$2"
  if [ -n "${aps_list}" ]; then
    printf '%s · %s\n' "${aps_list}" "${aps_item}"
  else
    printf '%s\n' "${aps_item}"
  fi
}

build_from_source_and_install() {
  bfs_src="$1"
  bfs_version="$2"
  bfs_install_dir="$3"
  bfs_auth_token="$4"
  bfs_managed_src="${5:-}"
  bfs_is_remote=0
  bfs_total_start="$(now_tenths)"
  bfs_steps=""
  bfs_prev_rev=""
  bfs_new_rev=""
  IMP_INSTALLED_SOURCE_DIR=""
  IMP_INSTALLED_GIT_URL=""
  IMP_BUILD_SUMMARY=""

  activate_cargo_env
  ensure_rust_toolchain 1
  ensure_c_compiler 1

  if [ -z "${bfs_src}" ]; then
    bfs_is_remote=1
    bfs_fetch_start="$(now_tenths)"
    if [ "${bfs_version}" = "latest" ]; then
      IMP_INSTALLED_CHANNEL="head"
      if [ -n "${IMP_SOURCE_ARCHIVE_URL:-}" ]; then
        bfs_src="${IMP_TMP_DIR}/src"
        fetch_remote_source "${bfs_src}" "${bfs_version}" "${bfs_auth_token}"
        warn "Installed from source archive without a managed git checkout; automatic origin/${IMP_DEFAULT_BRANCH} update tracking is disabled."
      elif has_usable_git; then
        [ -n "${bfs_managed_src}" ] \
          || die "HOME is unset; pass --src-dir or IMP_SRC_DIR to place the managed --head git checkout."
        if [ -e "${bfs_managed_src}/.git" ]; then
          bfs_prev_rev="$(git -C "${bfs_managed_src}" rev-parse --short=12 HEAD 2>/dev/null || true)"
        fi
        bfs_git_url="${IMP_GIT_URL:-${IMP_DEFAULT_GIT_URL}}"
        sync_head_checkout "${bfs_managed_src}" "${bfs_git_url}" "${IMP_DEFAULT_BRANCH}" "${bfs_auth_token}"
        bfs_src="$(cd "${bfs_managed_src}" && pwd)"
        bfs_new_rev="$(git -C "${bfs_src}" rev-parse --short=12 HEAD 2>/dev/null || true)"
        IMP_INSTALLED_SOURCE_DIR="${bfs_src}"
        IMP_INSTALLED_GIT_URL="${bfs_git_url}"
      elif [ -n "${bfs_auth_token}" ] && [ -z "${IMP_GIT_URL:-}" ]; then
        bfs_src="${IMP_TMP_DIR}/src"
        fetch_remote_source "${bfs_src}" "${bfs_version}" "${bfs_auth_token}"
        warn "git was not found; built from GitHub API tarball without a managed checkout. Install git and re-run --head to track origin/${IMP_DEFAULT_BRANCH}."
      else
        die "git is required to clone and track ${IMP_GIT_URL:-${IMP_DEFAULT_GIT_URL}} (${IMP_DEFAULT_BRANCH} HEAD). Install git (e.g. 'xcode-select --install' on macOS or your distro's git package) and re-run, or set IMP_SOURCE_ARCHIVE_URL for a one-off archive build."
      fi
    else
      IMP_INSTALLED_CHANNEL="release"
      bfs_src="${IMP_TMP_DIR}/src"
      fetch_remote_source "${bfs_src}" "${bfs_version}" "${bfs_auth_token}"
    fi
    bfs_fetch_fmt="$(elapsed_since_fmt "${bfs_fetch_start}")"
    if [ -n "${bfs_fetch_fmt}" ]; then
      log "Fetched source (${bfs_fetch_fmt})"
      bfs_steps="$(append_step_summary "${bfs_steps}" "fetch ${bfs_fetch_fmt}")"
    fi
  elif [ "${bfs_version}" != "latest" ]; then
    IMP_INSTALLED_CHANNEL="release"
  else
    IMP_INSTALLED_CHANNEL="head"
    if [ -e "${bfs_src}/.git" ] && has_usable_git; then
      bfs_local_origin="$(git -C "${bfs_src}" remote get-url origin 2>/dev/null || true)"
      if [ -n "${bfs_local_origin}" ]; then
        IMP_INSTALLED_SOURCE_DIR="${bfs_src}"
        if is_safe_metadata_git_url "${bfs_local_origin}"; then
          IMP_INSTALLED_GIT_URL="${bfs_local_origin}"
        fi
      fi
    fi
  fi

  # The OSS git export omits Cargo.lock (gitignored), so a persistent --head
  # checkout generates an untracked lockfile on its first build. Only pass
  # --locked when Cargo.lock is tracked by git (or outside a git checkout) so
  # later fast-forwards that update Cargo.toml do not fail on a stale lockfile.
  bfs_use_locked=0
  if [ -f "${bfs_src}/Cargo.lock" ]; then
    if [ -e "${bfs_src}/.git" ] && has_usable_git; then
      if git -C "${bfs_src}" ls-files --error-unmatch Cargo.lock >/dev/null 2>&1; then
        bfs_use_locked=1
      fi
    else
      bfs_use_locked=1
    fi
  fi

  bfs_target_dir="${CARGO_TARGET_DIR:-${bfs_src}/target}"
  bfs_target_dir="$(strip_trailing_slashes "${bfs_target_dir}")"

  bfs_opt_disp="${CARGO_PROFILE_RELEASE_OPT_LEVEL:-1}"
  bfs_lto_disp="${CARGO_PROFILE_RELEASE_LTO:-off}"
  bfs_cgu_disp="${CARGO_PROFILE_RELEASE_CODEGEN_UNITS:-256}"
  bfs_cargo_start="$(now_tenths)"
  log "Building imp from source (${bfs_src})..."
  (
    # Keep 1P workspace crates fast to compile (opt-level=1, lto=off, cgu=256)
    # while keeping 3P dependencies at opt-level=2, matching release.yml and
    # `imp upgrade`. Respect explicit caller overrides in every variable.
    CARGO_TARGET_DIR="${bfs_target_dir}"
    CARGO_PROFILE_RELEASE_OPT_LEVEL="${CARGO_PROFILE_RELEASE_OPT_LEVEL:-1}"
    CARGO_PROFILE_RELEASE_LTO="${CARGO_PROFILE_RELEASE_LTO:-off}"
    CARGO_PROFILE_RELEASE_CODEGEN_UNITS="${CARGO_PROFILE_RELEASE_CODEGEN_UNITS:-256}"
    export CARGO_TARGET_DIR CARGO_PROFILE_RELEASE_OPT_LEVEL CARGO_PROFILE_RELEASE_LTO CARGO_PROFILE_RELEASE_CODEGEN_UNITS

    if [ "${IMP_OS}" = "darwin" ]; then
      CARGO_PROFILE_RELEASE_SPLIT_DEBUGINFO="${CARGO_PROFILE_RELEASE_SPLIT_DEBUGINFO:-unpacked}"
      export CARGO_PROFILE_RELEASE_SPLIT_DEBUGINFO
    fi

    # Color precedence matches imp CLI style.rs: IMP_AGENT and NO_COLOR always win,
    # then explicit CARGO_TERM_COLOR (e.g. passed by `imp upgrade`), then FORCE_COLOR / TTY.
    bfs_agent_lc="$(printf '%s' "${IMP_AGENT:-}" | tr '[:upper:]' '[:lower:]')"
    case "${bfs_agent_lc}" in
      1|true|yes) bfs_color="never" ;;
      *)
        if [ -n "${NO_COLOR:-}" ]; then
          bfs_color="never"
        elif [ -n "${CARGO_TERM_COLOR:-}" ]; then
          bfs_color="${CARGO_TERM_COLOR}"
        else
          bfs_fc_lc="$(printf '%s' "${FORCE_COLOR:-}" | tr '[:upper:]' '[:lower:]')"
          bfs_cfc_lc="$(printf '%s' "${CLICOLOR_FORCE:-}" | tr '[:upper:]' '[:lower:]')"
          bfs_term_lc="$(printf '%s' "${TERM:-}" | tr '[:upper:]' '[:lower:]')"
          bfs_forced=0
          for bfs_fv in "${bfs_fc_lc}" "${bfs_cfc_lc}"; do
            if [ -n "${bfs_fv}" ] && [ "${bfs_fv}" != "0" ] && [ "${bfs_fv}" != "false" ]; then
              bfs_forced=1
            fi
          done
          if [ "${bfs_forced}" = "1" ]; then
            bfs_color="always"
          elif [ "${bfs_term_lc}" = "dumb" ] || [ ! -t 2 ]; then
            bfs_color="never"
          else
            bfs_color="always"
          fi
        fi
        ;;
    esac
    CARGO_TERM_COLOR="${bfs_color}"
    export CARGO_TERM_COLOR

    # Auto-enable sccache when installed and healthy; never override explicit
    # RUSTC_WRAPPER (including empty "") or CARGO_BUILD_RUSTC_WRAPPER.
    bfs_sccache_active=0
    if [ -n "${RUSTC_WRAPPER+x}" ] || [ -n "${CARGO_BUILD_RUSTC_WRAPPER+x}" ]; then
      bfs_cur_wrap="${RUSTC_WRAPPER-${CARGO_BUILD_RUSTC_WRAPPER-}}"
      case "$(basename -- "${bfs_cur_wrap:-_}" 2>/dev/null || printf '')" in
        sccache|sccache.exe) bfs_sccache_active=1 ;;
      esac
    elif has_cmd sccache; then
      bfs_sccache_bin="$(command -v sccache)"
      bfs_sccache_ok=0
      if has_cmd timeout; then
        timeout 3 "${bfs_sccache_bin}" --show-stats >/dev/null 2>&1 && bfs_sccache_ok=1
      elif has_cmd gtimeout; then
        gtimeout 3 "${bfs_sccache_bin}" --show-stats >/dev/null 2>&1 && bfs_sccache_ok=1
      elif has_cmd perl; then
        perl -e 'alarm 3; exec @ARGV' -- "${bfs_sccache_bin}" --show-stats >/dev/null 2>&1 && bfs_sccache_ok=1
      else
        "${bfs_sccache_bin}" --show-stats >/dev/null 2>&1 && bfs_sccache_ok=1
      fi
      if [ "${bfs_sccache_ok}" = "1" ]; then
        RUSTC_WRAPPER="${bfs_sccache_bin}"
        export RUSTC_WRAPPER
        bfs_sccache_active=1
      fi
    fi

    # sccache cannot cache incremental builds; otherwise reuse incremental cache.
    if [ -z "${CARGO_INCREMENTAL:-}" ]; then
      if [ "${bfs_sccache_active}" = "1" ]; then
        CARGO_INCREMENTAL="0"
      else
        CARGO_INCREMENTAL="1"
      fi
      export CARGO_INCREMENTAL
    fi

    # Auto-select mold/lld on Linux only; keep native Apple ld-prime on macOS
    # and never clobber CARGO_ENCODED_RUSTFLAGS or an explicit caller linker.
    if [ "${IMP_OS}" = "linux" ] && [ -z "${CARGO_ENCODED_RUSTFLAGS+x}" ]; then
      case "${RUSTFLAGS:-}" in
        *-fuse-ld=*|*linker=*|*linker-flavor=*|*linker-features=*) ;;
        *)
          bfs_linker_flag=""
          if has_cmd mold || has_cmd ld.mold; then
            bfs_linker_flag="-C link-arg=-fuse-ld=mold"
          elif has_cmd ld.lld || has_cmd lld; then
            bfs_linker_flag="-C link-arg=-fuse-ld=lld"
          fi
          if [ -n "${bfs_linker_flag}" ]; then
            RUSTFLAGS="${RUSTFLAGS:+${RUSTFLAGS} }${bfs_linker_flag}"
            export RUSTFLAGS
          fi
          ;;
      esac
    fi

    set -- build --release
    if [ "${bfs_use_locked}" = "1" ]; then
      set -- "$@" --locked
    fi
    set -- "$@" --manifest-path "${bfs_src}/Cargo.toml" \
      -p impromptu --features ui --bin imp \
      --config 'profile.release.package."*".opt-level=2' \
      --color "${bfs_color}"
    exec cargo "$@"
  ) || {
    bfs_cargo_fmt="$(elapsed_since_fmt "${bfs_cargo_start}")"
    if [ -n "${bfs_cargo_fmt}" ]; then
      die "cargo build failed in ${bfs_src} (after ${bfs_cargo_fmt})"
    fi
    die "cargo build failed in ${bfs_src}"
  }
  bfs_cargo_fmt="$(elapsed_since_fmt "${bfs_cargo_start}")"
  if [ -n "${bfs_cargo_fmt}" ]; then
    log "Compiled imp (${bfs_cargo_fmt})"
    bfs_steps="$(append_step_summary "${bfs_steps}" "cargo ${bfs_cargo_fmt}")"
  fi

  bfs_built="${bfs_target_dir}/release/imp"
  [ -f "${bfs_built}" ] || die "cargo build succeeded but binary was not found at ${bfs_built}"

  bfs_install_start="$(now_tenths)"
  log "Installing imp to ${bfs_install_dir}..."
  stage_and_install_bin "${bfs_built}" "${bfs_install_dir}" "built"
  bfs_install_fmt="$(elapsed_since_fmt "${bfs_install_start}")"
  if [ -n "${bfs_install_fmt}" ]; then
    log "Installed binary (${bfs_install_fmt})"
    bfs_steps="$(append_step_summary "${bfs_steps}" "install ${bfs_install_fmt}")"
  fi

  bfs_total_fmt="$(elapsed_since_fmt "${bfs_total_start}")"
  bfs_size_fmt=""
  if has_cmd wc; then
    bfs_size_bytes="$(wc -c < "${bfs_install_dir}/imp" 2>/dev/null | tr -d '[:space:]' || true)"
    bfs_size_fmt="$(format_bytes_human "${bfs_size_bytes}")"
  fi
  if [ -n "${bfs_total_fmt}" ]; then
    bfs_summary=""
    if [ -n "${bfs_prev_rev}" ] && [ -n "${bfs_new_rev}" ]; then
      bfs_summary="${bfs_prev_rev} -> ${bfs_new_rev} | "
    elif [ -n "${bfs_new_rev}" ]; then
      bfs_summary="${bfs_new_rev} | "
    fi
    if [ -n "${bfs_steps}" ]; then
      bfs_summary="${bfs_summary}${bfs_steps} | "
    fi
    bfs_summary="${bfs_summary}total ${bfs_total_fmt}"
    if [ -n "${bfs_size_fmt}" ]; then
      bfs_summary="${bfs_summary} | binary ${bfs_size_fmt}"
    fi
    IMP_BUILD_SUMMARY="${bfs_summary} | profile release (opt=${bfs_opt_disp}, lto=${bfs_lto_disp}, cgu=${bfs_cgu_disp})"
  fi
  if [ "${bfs_is_remote}" = "1" ]; then
    if [ "${bfs_version}" = "latest" ]; then
      IMP_RESOLVED_VERSION="${IMP_DEFAULT_BRANCH}-head"
    else
      IMP_RESOLVED_VERSION="${bfs_version}-source"
    fi
  else
    IMP_RESOLVED_VERSION="source"
  fi
}

resolve_user_paths() {
  IMP_CFG_BASE=""
  IMP_CFG_DIR=""
  IMP_CFG_PATH=""
  IMP_INSTALL_META_PATH=""
  IMP_STATE_DIR=""
  IMP_STORE_PATH=""
  IMP_DEFAULT_SRC_DIR=""

  # Match impromptu_core::config::default_config_path(): XDG_CONFIG_HOME when set,
  # otherwise ~/Library/Application Support on macOS and ~/.config on Linux.
  if [ -n "${XDG_CONFIG_HOME:-}" ]; then
    IMP_CFG_BASE="$(strip_trailing_slashes "${XDG_CONFIG_HOME}")"
  elif [ -n "${HOME:-}" ]; then
    if [ "${IMP_OS}" = "darwin" ]; then
      IMP_CFG_BASE="$(strip_trailing_slashes "${HOME}")/Library/Application Support"
    else
      IMP_CFG_BASE="$(strip_trailing_slashes "${HOME}")/.config"
    fi
  fi

  if [ -n "${IMP_CFG_BASE}" ]; then
    IMP_CFG_DIR="${IMP_CFG_BASE}/impromptu"
    IMP_CFG_PATH="${IMP_CFG_DIR}/config.toml"
    IMP_INSTALL_META_PATH="${IMP_CFG_DIR}/install.toml"
  fi

  if [ -n "${XDG_STATE_HOME:-}" ]; then
    IMP_STATE_DIR="$(strip_trailing_slashes "${XDG_STATE_HOME}")/impromptu"
  elif [ -n "${HOME:-}" ]; then
    IMP_STATE_DIR="$(strip_trailing_slashes "${HOME}")/.local/state/impromptu"
  fi
  if [ -n "${IMP_STATE_DIR}" ]; then
    IMP_STORE_PATH="${IMP_STATE_DIR}/store.db"
  fi

  if [ -n "${XDG_DATA_HOME:-}" ]; then
    IMP_DEFAULT_SRC_DIR="$(strip_trailing_slashes "${XDG_DATA_HOME}")/impromptu/src"
  elif [ -n "${HOME:-}" ]; then
    IMP_DEFAULT_SRC_DIR="$(strip_trailing_slashes "${HOME}")/.local/share/impromptu/src"
  fi
}

supports_imp_setup() {
  sis_bin="$1"
  "${sis_bin}" up --help 2>/dev/null | grep -Fq -- '--tailscale'
}

supports_imp_init_only() {
  siio_bin="$1"
  if [ -n "${IMP_TMP_DIR:-}" ]; then
    env -u IMP_CONFIG -u IMP_CONFIG_PATH \
      XDG_CONFIG_HOME="${IMP_TMP_DIR}/probe-cfg" \
      XDG_STATE_HOME="${IMP_TMP_DIR}/probe-state" \
      "${siio_bin}" up --init-only --dry-run >/dev/null 2>&1
  else
    "${siio_bin}" up --init-only --dry-run >/dev/null 2>&1
  fi
}

supports_imp_guided_setup() {
  sigs_bin="$1"
  "${sigs_bin}" up --help 2>/dev/null | grep -Fq -- '--setup'
}

supports_imp_pair() {
  sip_bin="$1"
  "${sip_bin}" pair --help >/dev/null 2>&1
}

has_existing_config() {
  [ -n "${IMP_CFG_PATH}" ] && { [ -e "${IMP_CFG_PATH}" ] || [ -L "${IMP_CFG_PATH}" ]; }
}

has_interactive_tty() {
  # Probe opening /dev/tty as well as -r: /dev/tty is typically mode 0666 even
  # when a process has no controlling terminal (open fails with ENXIO).
  [ -t 1 ] && [ -r /dev/tty ] && (: </dev/tty) 2>/dev/null
}

should_auto_run_setup() {
  sars_had_config="$1"
  sars_no_setup="$2"
  sars_has_addons="$3"
  [ "${sars_had_config}" = "0" ] \
    && [ "${sars_no_setup}" = "0" ] \
    && [ "${sars_has_addons}" = "0" ] \
    && [ "${IMP_ASSUME_YES}" = "0" ] \
    && [ -z "${CI:-}" ] \
    && has_interactive_tty
}

toml_escape_basic() {
  printf '%s' "$1" | sed 's/\\/\\\\/g; s/"/\\"/g'
}

read_configured_ui_port() {
  rcp_cfg="$1"
  [ -n "${rcp_cfg}" ] && [ -f "${rcp_cfg}" ] && has_cmd awk || return 0
  awk '
    {
      line = $0
      sub(/[[:space:]]*#.*/, "", line)
      if (line ~ /^[[:space:]]*\[ui\][[:space:]]*$/) { in_ui = 1; next }
      if (line ~ /^[[:space:]]*\[/) { in_ui = 0; next }
      if (in_ui && line ~ /^[[:space:]]*port[[:space:]]*=[[:space:]]*[0-9]+[[:space:]]*$/) {
        sub(/^[^=]*=[[:space:]]*/, "", line)
        sub(/[[:space:]]*$/, "", line)
        p = line + 0
        if (p >= 1 && p <= 65535) { print p; exit }
      }
    }
  ' "${rcp_cfg}" 2>/dev/null || true
}

init_user_config_state() {
  ics_imp_bin="$1"
  ics_port="$2"
  ics_port_set="$3"

  if supports_imp_setup "${ics_imp_bin}" && supports_imp_init_only "${ics_imp_bin}"; then
    if [ "${ics_port_set}" = "1" ]; then
      "${ics_imp_bin}" up --init-only --port "${ics_port}"
    else
      "${ics_imp_bin}" up --init-only
    fi
    return 0
  fi

  resolve_user_paths
  if [ -z "${IMP_CFG_DIR}" ] || [ -z "${IMP_STATE_DIR}" ]; then
    warn "HOME is unset; skipping config/state directory initialization."
    return 0
  fi

  if [ ! -d "${IMP_CFG_DIR}" ]; then
    (umask 077 && mkdir -p "${IMP_CFG_DIR}") \
      || die "could not create config directory ${IMP_CFG_DIR}"
  fi
  if [ ! -d "${IMP_STATE_DIR}" ]; then
    (umask 077 && mkdir -p "${IMP_STATE_DIR}") \
      || die "could not create state directory ${IMP_STATE_DIR}"
  fi

  if [ -e "${IMP_CFG_PATH}" ] || [ -L "${IMP_CFG_PATH}" ]; then
    log "Preserved existing config: ${IMP_CFG_PATH}"
  else
    ics_store_esc="$(toml_escape_basic "${IMP_STORE_PATH}")"
    if (
      umask 077
      set -C
      cat > "${IMP_CFG_PATH}" <<EOF
# Impromptu local configuration.
# Edit directly or re-run install.sh safely (existing files are never overwritten).

[store]
path = "${ics_store_esc}"

[ui]
bind = "127.0.0.1"
port = ${ics_port}
device_auth = true
# For private Tailscale HTTPS + mobile/PWA pairing, run 'imp up --tailscale'
# (populates auth_token, device_auth, public_url, and trusted_proxies).
EOF
    ) 2>/dev/null; then
      log "Initialized starter config: ${IMP_CFG_PATH}"
    elif [ -e "${IMP_CFG_PATH}" ] || [ -L "${IMP_CFG_PATH}" ]; then
      log "Preserved existing config: ${IMP_CFG_PATH}"
    else
      die "could not create starter config ${IMP_CFG_PATH}"
    fi
  fi

  if [ -e "${IMP_STORE_PATH}" ] || [ -L "${IMP_STORE_PATH}" ]; then
    log "Preserved existing SQLite store: ${IMP_STORE_PATH}"
  else
    log "State directory ready: ${IMP_STATE_DIR}"
  fi
}

toml_require_single_line() {
  trs_val="$1"
  trs_label="$2"
  if printf '%s' "${trs_val}" | LC_ALL=C grep -q '[[:cntrl:]]'; then
    die "${trs_label} must not contain control characters"
  fi
  case "${trs_val}" in
    *'
'*)
      die "${trs_label} must be a single line"
      ;;
  esac
}

write_install_metadata() {
  wim_channel="$1"
  wim_install_dir="$2"
  wim_version="$3"
  wim_base_url="$4"
  wim_source_dir="$5"
  wim_git_url="$6"

  resolve_user_paths
  if [ -z "${IMP_CFG_DIR}" ] || [ -z "${IMP_INSTALL_META_PATH}" ]; then
    return 0
  fi
  if [ ! -d "${IMP_CFG_DIR}" ]; then
    (umask 077 && mkdir -p "${IMP_CFG_DIR}") \
      || die "could not create config directory ${IMP_CFG_DIR}"
  fi
  if [ -L "${IMP_INSTALL_META_PATH}" ]; then
    die "refusing to overwrite symlinked install metadata at ${IMP_INSTALL_META_PATH}"
  fi

  toml_require_single_line "${wim_install_dir}" "install_dir"
  [ -n "${wim_source_dir}" ] && toml_require_single_line "${wim_source_dir}" "source_dir"
  [ -n "${wim_git_url}" ] && toml_require_single_line "${wim_git_url}" "git_url"
  [ -n "${wim_base_url}" ] && toml_require_single_line "${wim_base_url}" "release_base_url"

  # Timestamp-free, atomic 0600 write so re-runs stay byte-for-byte idempotent
  # and user config.toml is never modified when switching --release <-> --head.
  IMP_STAGED_META="$(mktemp "${IMP_CFG_DIR}/.install.toml.tmp.XXXXXX")" \
    || die "could not create temporary file in ${IMP_CFG_DIR}"
  chmod 0600 "${IMP_STAGED_META}"
  {
    printf '# Managed by Impromptu install.sh (active install/update channel).\n'
    printf '# Explicit [upgrade] settings in config.toml take precedence.\n'
    printf 'channel = "%s"\n' "${wim_channel}"
    printf 'repo = "%s"\n' "${IMP_REPO}"
    printf 'install_dir = "%s"\n' "$(toml_escape_basic "${wim_install_dir}")"
    if [ "${wim_channel}" = "release" ]; then
      case "${wim_version}" in
        v*) printf 'version = "%s"\n' "$(toml_escape_basic "${wim_version}")" ;;
      esac
      case "${wim_base_url}" in
        https://*)
          if is_safe_metadata_git_url "${wim_base_url}"; then
            printf 'release_base_url = "%s"\n' "$(toml_escape_basic "${wim_base_url}")"
          fi
          ;;
      esac
    elif [ -n "${wim_source_dir}" ]; then
      printf 'source_dir = "%s"\n' "$(toml_escape_basic "${wim_source_dir}")"
      printf 'remote = "origin"\n'
      printf 'branch = "%s"\n' "${IMP_DEFAULT_BRANCH}"
      if [ -n "${wim_git_url}" ] && [ "${wim_git_url}" != "${IMP_DEFAULT_GIT_URL}" ] \
        && is_safe_metadata_git_url "${wim_git_url}"; then
        printf 'git_url = "%s"\n' "$(toml_escape_basic "${wim_git_url}")"
      fi
    fi
  } > "${IMP_STAGED_META}"
  mv -f "${IMP_STAGED_META}" "${IMP_INSTALL_META_PATH}"
  IMP_STAGED_META=""

  if [ "${wim_channel}" = "release" ]; then
    log "Update channel: release (tracks GitHub Releases for ${IMP_REPO}; ${IMP_INSTALL_META_PATH})"
  elif [ -n "${wim_source_dir}" ]; then
    log "Update channel: head (tracks origin/${IMP_DEFAULT_BRANCH} in ${wim_source_dir}; ${IMP_INSTALL_META_PATH})"
  else
    log "Update channel: head (no managed git checkout; ${IMP_INSTALL_META_PATH})"
  fi
}

print_dry_run_plan() {
  pdr_install_dir="$1"
  pdr_from_source="$2"
  pdr_local_src="$3"
  pdr_version="$4"
  pdr_base_url="$5"
  pdr_port="$6"
  pdr_with_service="$7"
  pdr_with_tailscale="$8"
  pdr_no_modify_path="$9"
  shift 9
  pdr_https_port="${1:-${IMP_DEFAULT_HTTPS_PORT}}"
  pdr_pair="${2:-0}"
  pdr_no_setup="${3:-0}"
  pdr_src_dir="${4:-}"
  pdr_no_tailscale="${5:-0}"

  resolve_user_paths
  pdr_channel="release"
  log "[dry-run] Target platform: ${IMP_TARGET}"
  if [ "${pdr_from_source}" = "1" ]; then
    [ "${pdr_version}" = "latest" ] && pdr_channel="head"
    if [ -n "${pdr_local_src}" ]; then
      log "[dry-run] Install source: cargo build --release --manifest-path ${pdr_local_src}/Cargo.toml -p impromptu --features ui --bin imp"
    else
      pdr_ref="${pdr_version}"
      [ "${pdr_ref}" = "latest" ] && pdr_ref="${IMP_DEFAULT_BRANCH}"
      if [ -n "${IMP_SOURCE_ARCHIVE_URL:-}" ]; then
        log "[dry-run] Install source: fetch ${IMP_SOURCE_ARCHIVE_URL} + cargo build --release -p impromptu --features ui --bin imp"
      elif [ "${pdr_version}" = "latest" ]; then
        log "[dry-run] Install source: git clone/pull --ff-only ${IMP_GIT_URL:-${IMP_DEFAULT_GIT_URL}} (${pdr_ref} HEAD) -> ${pdr_src_dir:-${IMP_DEFAULT_SRC_DIR}} + cargo build --release -p impromptu --features ui --bin imp"
      else
        log "[dry-run] Install source: fetch ${IMP_GIT_URL:-${IMP_DEFAULT_GIT_URL}} (${pdr_ref}) + cargo build --release -p impromptu --features ui --bin imp"
      fi
    fi
  else
    log "[dry-run] Install source: prebuilt release (${pdr_version}) from ${pdr_base_url}"
  fi
  log "[dry-run] Binary destination: ${pdr_install_dir}/imp (verify with '${pdr_install_dir}/imp --version')"
  if [ -n "${IMP_INSTALL_META_PATH}" ]; then
    log "[dry-run] Update channel: write channel = \"${pdr_channel}\" to ${IMP_INSTALL_META_PATH}"
  fi

  if [ -n "${IMP_CFG_PATH}" ]; then
    if [ -e "${IMP_CFG_PATH}" ] || [ -L "${IMP_CFG_PATH}" ]; then
      log "[dry-run] Config: preserve existing ${IMP_CFG_PATH}"
    else
      log "[dry-run] Config: create ${IMP_CFG_PATH} (port ${pdr_port})"
    fi
  fi
  if [ -n "${IMP_STORE_PATH}" ]; then
    if [ -e "${IMP_STORE_PATH}" ] || [ -L "${IMP_STORE_PATH}" ]; then
      log "[dry-run] State: preserve existing ${IMP_STORE_PATH}"
    else
      log "[dry-run] State: ensure directory ${IMP_STATE_DIR} (SQLite path ${IMP_STORE_PATH})"
    fi
  fi
  if [ "${pdr_no_modify_path}" = "1" ] || dir_in_path "${pdr_install_dir}"; then
    log "[dry-run] PATH: leave shell profile unchanged"
  else
    log "[dry-run] PATH: add ${pdr_install_dir} to shell profile if missing"
  fi

  if [ "${pdr_with_service}" = "1" ]; then
    if [ "${IMP_OS}" = "darwin" ]; then
      pdr_unit="${HOME:-~}/Library/LaunchAgents/dev.impromptu.server.plist"
      log "[dry-run] Optional add-on (service): install launchd LaunchAgent ${pdr_unit} -> http://127.0.0.1:${pdr_port} ('${pdr_install_dir}/imp up --service --port ${pdr_port}')"
    else
      pdr_unit="${IMP_CFG_BASE:-${HOME:-~}/.config}/systemd/user/impromptu.service"
      log "[dry-run] Optional add-on (service): install systemd --user unit ${pdr_unit} -> http://127.0.0.1:${pdr_port} ('${pdr_install_dir}/imp up --service --port ${pdr_port}')"
    fi
  fi
  if [ "${pdr_with_tailscale}" = "1" ]; then
    pdr_ts_url="https://<host>.<tailnet>.ts.net"
    if [ "${pdr_https_port}" != "${IMP_DEFAULT_HTTPS_PORT}" ]; then
      pdr_ts_url="${pdr_ts_url}:${pdr_https_port}"
    fi
    log "[dry-run] Optional add-on (tailscale): configure 'tailscale serve --bg --https=${pdr_https_port} http://127.0.0.1:${pdr_port}' -> ${pdr_ts_url}"
  elif [ "${pdr_no_tailscale}" = "1" ]; then
    log "[dry-run] Tailscale: skip auto-discovery (--no-tailscale)"
  elif [ "${pdr_no_setup}" = "1" ]; then
    log "[dry-run] Tailscale: skip auto-discovery (--no-setup)"
  else
    log "[dry-run] Tailscale: auto-discover running node (read-only 'tailscale status --json', <=${IMP_TAILSCALE_PROBE_TIMEOUT_SECS}s); if Running, run '${pdr_install_dir}/imp up --tailscale' (non-fatal; pass --no-tailscale to skip)"
  fi
  if [ "${pdr_pair}" = "1" ]; then
    log "[dry-run] Optional add-on (pair): run '${pdr_install_dir}/imp pair' after setup on an interactive TTY (skipped on --yes or non-TTY)"
  fi
  pdr_had_config=0
  if has_existing_config; then
    pdr_had_config=1
  fi
  pdr_has_addons=0
  if [ "${pdr_with_service}" = "1" ] || [ "${pdr_with_tailscale}" = "1" ] || [ "${pdr_pair}" = "1" ]; then
    pdr_has_addons=1
  fi
  if should_auto_run_setup "${pdr_had_config}" "${pdr_no_setup}" "${pdr_has_addons}"; then
    log "[dry-run] Setup: run '${pdr_install_dir}/imp up --setup </dev/tty' (first-time interactive setup)"
  elif [ "${pdr_had_config}" = "1" ]; then
    log "[dry-run] Setup: skip automatic 'imp up --setup' (existing config)"
  else
    log "[dry-run] Setup: skip automatic 'imp up --setup' (non-interactive, CI, opt-out, or explicit add-ons)"
  fi
  log "[dry-run] No files or host services were modified."
}

sh_single_quote() {
  printf "'"
  printf '%s' "$1" | sed "s/'/'\\\\''/g"
  printf "'"
}

strip_trailing_slashes() {
  sts_val="$1"
  while [ "${sts_val}" != "/" ] && [ "${sts_val%/}" != "${sts_val}" ]; do
    sts_val="${sts_val%/}"
  done
  printf '%s\n' "${sts_val}"
}

dir_in_path() {
  dip_want="$(strip_trailing_slashes "$1")"
  dip_old_ifs="${IFS}"
  IFS=":"
  set -f
  # shellcheck disable=SC2086
  for dip_entry in ${PATH:-}; do
    set +f
    IFS="${dip_old_ifs}"
    [ -n "${dip_entry}" ] || continue
    if [ "$(strip_trailing_slashes "${dip_entry}")" = "${dip_want}" ]; then
      return 0
    fi
  done
  set +f
  IFS="${dip_old_ifs}"
  return 1
}

configure_path() {
  cp_dir="$1"
  cp_no_modify="$2"

  if dir_in_path "${cp_dir}"; then
    return 0
  fi

  cp_shell="$(basename "${SHELL:-sh}")"
  cp_home="${HOME:-}"
  cp_is_default=0
  if [ -n "${cp_home}" ] && [ "${cp_dir}" = "$(strip_trailing_slashes "${cp_home}")/.local/bin" ]; then
    cp_is_default=1
  fi

  if [ "${cp_shell}" = "fish" ]; then
    if [ "${cp_is_default}" = "1" ]; then
      # shellcheck disable=SC2016
      cp_line='fish_add_path "$HOME/.local/bin"'
    else
      cp_line="fish_add_path -- $(sh_single_quote "${cp_dir}")"
    fi
    cp_profile="${XDG_CONFIG_HOME:-${cp_home}/.config}/fish/config.fish"
  else
    if [ "${cp_is_default}" = "1" ]; then
      # shellcheck disable=SC2016
      cp_line='export PATH="$HOME/.local/bin:$PATH"'
    else
      # shellcheck disable=SC2016
      cp_line="export PATH=$(sh_single_quote "${cp_dir}"):\"\$PATH\""
    fi
    case "${cp_shell}" in
      zsh)
        cp_profile="${ZDOTDIR:-${cp_home}}/.zshrc"
        ;;
      bash)
        if [ "${IMP_OS}" = "darwin" ]; then
          if [ -f "${cp_home}/.bash_profile" ] || [ ! -f "${cp_home}/.bashrc" ]; then
            cp_profile="${cp_home}/.bash_profile"
          else
            cp_profile="${cp_home}/.bashrc"
          fi
        else
          cp_profile="${cp_home}/.bashrc"
        fi
        ;;
      *)
        cp_profile="${cp_home}/.profile"
        ;;
    esac
  fi

  if [ "${cp_no_modify}" = "1" ] || [ -z "${cp_home}" ]; then
    log "${cp_dir} is not in PATH. Add it with:"
    printf '  %s\n' "${cp_line}"
    return 0
  fi

  cp_block_state="none"
  if [ -f "${cp_profile}" ]; then
    cp_block_state="$(IMP_PATH_BEGIN="${IMP_PATH_BEGIN}" IMP_PATH_END="${IMP_PATH_END}" IMP_PATH_LINE="${cp_line}" awk '
      BEGIN {
        b = ENVIRON["IMP_PATH_BEGIN"]
        e = ENVIRON["IMP_PATH_END"]
        want = ENVIRON["IMP_PATH_LINE"]
        in_b = 0; bc = 0; ec = 0; body_n = 0; body = ""; bad = 0
      }
      $0 == b { if (in_b || bc > 0) bad = 1; in_b = 1; bc++; next }
      $0 == e { if (!in_b) bad = 1; in_b = 0; ec++; next }
      in_b { body_n++; body = $0 }
      END {
        if (bc == 0 && ec == 0) print "none"
        else if (bad || in_b || bc != 1 || ec != 1) print "malformed"
        else if (body_n == 1 && body == want) print "match"
        else print "update"
      }
    ' "${cp_profile}")"
  fi

  cp_parent="$(dirname "${cp_profile}")"
  case "${cp_block_state}" in
    match)
      log "PATH entry already present in ${cp_profile}."
      ;;
    malformed)
      warn "Found unmatched '${IMP_PATH_BEGIN}' / '${IMP_PATH_END}' markers in ${cp_profile}; leaving it untouched. Add manually:"
      printf '  %s\n' "${cp_line}"
      return 0
      ;;
    update)
      if [ -w "${cp_profile}" ] && [ -w "${cp_parent}" ] \
        && IMP_STAGED_PROFILE="$(mktemp "${cp_parent}/.imp-profile.tmp.XXXXXX" 2>/dev/null)"; then
        cp -p "${cp_profile}" "${IMP_STAGED_PROFILE}" 2>/dev/null || true
        IMP_PATH_BEGIN="${IMP_PATH_BEGIN}" IMP_PATH_END="${IMP_PATH_END}" IMP_PATH_LINE="${cp_line}" awk '
          BEGIN {
            b = ENVIRON["IMP_PATH_BEGIN"]
            e = ENVIRON["IMP_PATH_END"]
            want = ENVIRON["IMP_PATH_LINE"]
            in_b = 0
          }
          $0 == b { print b; print want; in_b = 1; next }
          $0 == e { print e; in_b = 0; next }
          !in_b { print }
        ' "${cp_profile}" > "${IMP_STAGED_PROFILE}"
        if [ -L "${cp_profile}" ]; then
          cat "${IMP_STAGED_PROFILE}" > "${cp_profile}"
          rm -f "${IMP_STAGED_PROFILE}"
        else
          mv -f "${IMP_STAGED_PROFILE}" "${cp_profile}"
        fi
        IMP_STAGED_PROFILE=""
        log "Updated ${cp_dir} in PATH block in ${cp_profile}."
      else
        warn "Could not update ${cp_profile}; add ${cp_dir} to PATH manually:"
        printf '  %s\n' "${cp_line}"
        return 0
      fi
      ;;
    none)
      if [ -f "${cp_profile}" ] && grep -Fqx -- "${cp_line}" "${cp_profile}"; then
        log "PATH entry already present in ${cp_profile}."
      elif mkdir -p "${cp_parent}" 2>/dev/null && {
        { [ -e "${cp_profile}" ] && [ -w "${cp_profile}" ]; } ||
        { [ ! -e "${cp_profile}" ] && [ -w "${cp_parent}" ]; }
      }; then
        cp_need_nl=0
        if [ -s "${cp_profile}" ]; then
          cp_need_nl=1
        fi
        {
          if [ "${cp_need_nl}" = "1" ]; then
            printf '\n'
          fi
          printf '%s\n%s\n%s\n' "${IMP_PATH_BEGIN}" "${cp_line}" "${IMP_PATH_END}"
        } >> "${cp_profile}"
        log "Added ${cp_dir} to PATH in ${cp_profile}."
      else
        warn "Could not update ${cp_profile}; add ${cp_dir} to PATH manually:"
        printf '  %s\n' "${cp_line}"
        return 0
      fi
      ;;
  esac

  log "To use imp in your current shell, run:"
  printf '  %s\n' "${cp_line}"
}

validate_authkey_file() {
  vaf_path="$1"
  if [ ! -f "${vaf_path}" ] || [ ! -r "${vaf_path}" ] || [ ! -s "${vaf_path}" ]; then
    die "Tailscale auth-key file '${vaf_path}' must be an existing, readable, non-empty file."
  fi
}

run_tailscale_up_with_key_file() {
  rtuk_interactive="$1"
  rtuk_key_path="$2"
  rtuk_bin="${3:-tailscale}"
  rtuk_err="${IMP_TMP_DIR}/ts_up.err"
  rtuk_rc=0

  # Suppress raw output on failure so an auth key can never leak into logs.
  "${rtuk_bin}" up --auth-key="file:${rtuk_key_path}" >/dev/null 2>"${rtuk_err}" || rtuk_rc=$?
  if [ "${rtuk_rc}" -ne 0 ] && [ "${IMP_OS}" = "linux" ] \
    && grep -Eqi 'access denied|permission denied|operator' "${rtuk_err}"; then
    rtuk_priv="$(resolve_priv_mode "tailscale" "${rtuk_interactive}")"
    case "${rtuk_priv}" in
      sudo-n|sudo-tty)
        rtuk_rc=0
        run_with_priv "${rtuk_priv}" "${rtuk_bin}" up --auth-key="file:${rtuk_key_path}" \
          >/dev/null 2>"${rtuk_err}" || rtuk_rc=$?
        ;;
    esac
  fi
  rm -f "${rtuk_err}"
  return "${rtuk_rc}"
}

resolve_tailscale_app_cli() {
  if [ "${IMP_OS}" = "darwin" ]; then
    rtb_app="${IMP_TAILSCALE_APP_CLI:-${IMP_TAILSCALE_DEFAULT_APP_CLI}}"
    if [ -f "${rtb_app}" ] && [ -x "${rtb_app}" ]; then
      case "${rtb_app}" in
        /*) printf '%s\n' "${rtb_app}" ;;
        *)
          rtb_dir="$(cd "$(dirname "${rtb_app}")" && pwd)"
          printf '%s/%s\n' "${rtb_dir}" "$(basename "${rtb_app}")"
          ;;
      esac
      return 0
    fi
  fi
  return 1
}

resolve_tailscale_bin() {
  if has_cmd tailscale; then
    command -v tailscale
    return 0
  fi
  resolve_tailscale_app_cli
}

probe_tailscale_status_json() {
  pts_bin="$1"
  pts_out="$2"
  if has_cmd timeout; then
    (timeout "${IMP_TAILSCALE_PROBE_TIMEOUT_SECS}" "${pts_bin}" status --json </dev/null >"${pts_out}" 2>/dev/null) 2>/dev/null
  elif has_cmd gtimeout; then
    (gtimeout "${IMP_TAILSCALE_PROBE_TIMEOUT_SECS}" "${pts_bin}" status --json </dev/null >"${pts_out}" 2>/dev/null) 2>/dev/null
  elif has_cmd sleep; then
    (
      "${pts_bin}" status --json </dev/null >"${pts_out}" 2>/dev/null &
      pts_pid=$!
      (
        pts_sp=""
        trap 'if [ -n "${pts_sp}" ]; then kill "${pts_sp}" 2>/dev/null || true; fi; exit 0' TERM
        sleep "${IMP_TAILSCALE_PROBE_TIMEOUT_SECS}" &
        pts_sp=$!
        wait "${pts_sp}" 2>/dev/null || true
        kill -TERM "${pts_pid}" 2>/dev/null || true
      ) </dev/null >/dev/null 2>&1 &
      pts_wd=$!
      pts_rc=0
      wait "${pts_pid}" 2>/dev/null || pts_rc=$?
      kill -TERM "${pts_wd}" 2>/dev/null || true
      wait "${pts_wd}" 2>/dev/null || true
      exit "${pts_rc}"
    ) </dev/null >/dev/null 2>&1
  else
    "${pts_bin}" status --json </dev/null >"${pts_out}" 2>/dev/null
  fi
}

# Probes PATH `tailscale` and (on macOS) the bundled Tailscale.app CLI, choosing
# whichever reports BackendState=Running (else the first reachable daemon, else
# the first installed candidate). Sets ct_path_bin, ct_ts_bin, ct_state, and
# ct_auth_url.
select_tailscale_bin_and_state() {
  stb_bounded="$1"
  stb_json="${IMP_TMP_DIR}/ts_status.json"
  ct_path_bin=""
  ct_ts_bin=""
  ct_state=""
  ct_auth_url=""
  if has_cmd tailscale; then
    ct_path_bin="$(command -v tailscale)"
    ct_ts_bin="${ct_path_bin}"
    if [ "${stb_bounded}" = "1" ]; then
      if probe_tailscale_status_json "${ct_path_bin}" "${stb_json}"; then
        ct_state="$(json_extract_string_field "${stb_json}" "BackendState")"
        ct_auth_url="$(json_extract_string_field "${stb_json}" "AuthURL")"
      fi
    elif "${ct_path_bin}" status --json >"${stb_json}" 2>/dev/null; then
      ct_state="$(json_extract_string_field "${stb_json}" "BackendState")"
      ct_auth_url="$(json_extract_string_field "${stb_json}" "AuthURL")"
    fi
    rm -f "${stb_json}"
  fi
  if [ "${ct_state}" != "Running" ]; then
    stb_app="$(resolve_tailscale_app_cli || true)"
    if [ -n "${stb_app}" ] && [ "${stb_app}" != "${ct_path_bin}" ]; then
      stb_app_state=""
      stb_app_auth_url=""
      if [ "${stb_bounded}" = "1" ]; then
        if probe_tailscale_status_json "${stb_app}" "${stb_json}"; then
          stb_app_state="$(json_extract_string_field "${stb_json}" "BackendState")"
          stb_app_auth_url="$(json_extract_string_field "${stb_json}" "AuthURL")"
        fi
      elif "${stb_app}" status --json >"${stb_json}" 2>/dev/null; then
        stb_app_state="$(json_extract_string_field "${stb_json}" "BackendState")"
        stb_app_auth_url="$(json_extract_string_field "${stb_json}" "AuthURL")"
      fi
      rm -f "${stb_json}"
      if [ "${stb_app_state}" = "Running" ] || [ -z "${ct_ts_bin}" ] \
        || { [ -z "${ct_state}" ] && [ -n "${stb_app_state}" ]; }; then
        ct_ts_bin="${stb_app}"
        ct_state="${stb_app_state}"
        ct_auth_url="${stb_app_auth_url}"
      fi
    fi
  fi
}

# Prints a safe, non-empty https:// AuthURL (<= 2048 bytes, single-line
# printable ASCII URL characters only, no whitespace or control bytes) or nothing.
clean_tailscale_auth_url() {
  ctau_raw="$1"
  [ "${#ctau_raw}" -le 2048 ] || return 0
  case "${ctau_raw}" in
    *'
'*) return 0 ;;
  esac
  if printf '%s\n' "${ctau_raw}" | LC_ALL=C grep -Eq '^https://[A-Za-z0-9][A-Za-z0-9._~:/?#@!$&'\''()*+,;=%-]*$'; then
    printf '%s\n' "${ctau_raw}"
  fi
}

configure_tailscale() {
  ct_imp_bin="$1"
  ct_port="$2"
  ct_port_set="$3"
  ct_https_port="$4"
  ct_https_port_set="$5"
  ct_authkey_file="$6"
  ct_auto="${7:-0}"

  if ! supports_imp_setup "${ct_imp_bin}"; then
    if [ "${ct_auto}" = "1" ]; then
      return 0
    fi
    die "installed imp (${IMP_INSTALLED_VERSION}) does not include 'imp up --tailscale'; install a newer release or re-run with --head or --from-source."
  fi
  ct_has_init_only=0
  if supports_imp_init_only "${ct_imp_bin}"; then
    ct_has_init_only=1
  elif [ "${ct_auto}" = "1" ]; then
    # Older pinned releases lacking --init-only would start a detached triad on
    # bare 'imp up --tailscale'; skip automatic Tailscale setup on those builds.
    return 0
  fi

  ct_ts_shim_dir=""
  ct_path_bin=""
  ct_ts_bin=""
  ct_state=""
  ct_auth_url=""
  if [ "${ct_auto}" = "1" ]; then
    # Auto-discovery: bounded read-only probe only. Never install, prompt, or
    # run `tailscale up`, and skip silently unless BackendState is Running.
    select_tailscale_bin_and_state 1
    [ -n "${ct_ts_bin}" ] || return 0
    [ "${ct_state}" = "Running" ] || return 0
    # Prepend a transient lowercase `tailscale` shim whenever we selected the
    # macOS Tailscale.app CLI (including over a stopped Homebrew `tailscale` on PATH).
    if [ "${ct_ts_bin}" != "${ct_path_bin}" ]; then
      ct_ts_shim_dir="${IMP_TMP_DIR}/ts-bin"
      if ! mkdir -p "${ct_ts_shim_dir}" || ! ln -sf "${ct_ts_bin}" "${ct_ts_shim_dir}/tailscale"; then
        rm -rf "${ct_ts_shim_dir}"
        warn "Tailscale is running at ${ct_ts_bin}, but could not prepare a temporary CLI shim; skipped automatic Tailscale setup. Enable CLI integration in Tailscale.app, then run 'imp up --tailscale'."
        return 0
      fi
    fi
  else
    ct_interactive=0
    if [ "${IMP_ASSUME_YES}" = "0" ] && [ -z "${CI:-}" ] && has_interactive_tty; then
      ct_interactive=1
    fi

    # State C: Tailscale CLI is not installed. Prompt only on an interactive TTY;
    # never silently download/install third-party binaries in non-interactive mode.
    if ! resolve_tailscale_bin >/dev/null 2>&1; then
      if [ "${IMP_OS}" = "darwin" ]; then
        ct_dl_url="https://tailscale.com/download/mac"
        ct_install_cmd="brew install --cask tailscale"
        ct_up_cmd="tailscale up"
        if [ "${ct_interactive}" = "1" ] && [ ! -d "/Applications/Tailscale.app" ] && has_cmd brew; then
          printf '[imp-install] Tailscale is not installed. Install via Homebrew (%s)? [y/N] ' "${ct_install_cmd}"
          IFS= read -r ct_ans </dev/tty || ct_ans=""
          case "${ct_ans}" in
            y|Y|yes|YES)
              brew install --cask tailscale </dev/tty \
                || die "Homebrew Tailscale install failed. Install from ${ct_dl_url}, run '${ct_up_cmd}', and re-run with --tailscale."
              ;;
          esac
        fi
      else
        ct_dl_url="https://tailscale.com/download/linux"
        ct_install_cmd="curl -fsSL ${IMP_TAILSCALE_INSTALL_URL} | sh"
        ct_up_cmd="sudo tailscale up"
        if [ "${ct_interactive}" = "1" ] && { has_cmd curl || has_cmd wget; }; then
          printf '[imp-install] Tailscale is not installed. Install via official Tailscale installer (%s)? [y/N] ' "${IMP_TAILSCALE_INSTALL_URL}"
          IFS= read -r ct_ans </dev/tty || ct_ans=""
          case "${ct_ans}" in
            y|Y|yes|YES)
              ct_ts_script="${IMP_TMP_DIR}/tailscale-install.sh"
              fetch_url "${IMP_TAILSCALE_INSTALL_URL}" "${ct_ts_script}" \
                || die "failed to download ${IMP_TAILSCALE_INSTALL_URL}. Install from ${ct_dl_url}, run '${ct_up_cmd}', and re-run with --tailscale."
              sh "${ct_ts_script}" </dev/tty \
                || die "Tailscale installer failed. Install from ${ct_dl_url}, run '${ct_up_cmd}', and re-run with --tailscale."
              rm -f "${ct_ts_script}"
              ;;
          esac
        fi
      fi

      if ! resolve_tailscale_bin >/dev/null 2>&1; then
        if [ "${IMP_OS}" = "darwin" ] && [ -d "/Applications/Tailscale.app" ]; then
          die "tailscale CLI was not found in PATH, but /Applications/Tailscale.app is installed. Enable CLI integration in Tailscale.app settings, run '${ct_up_cmd}', then re-run 'imp up --tailscale' (or re-run this installer with --tailscale)."
        fi
        die "tailscale CLI was not found in PATH. Install Tailscale with '${ct_install_cmd}' (or ${ct_dl_url}), authenticate with '${ct_up_cmd}', then re-run this installer with --tailscale (or 'imp up --tailscale') to resume idempotently."
      fi
    fi

    # State B: Installed, not logged in / stopped. State A (Running) skips straight
    # to `imp up --tailscale` with zero re-auth and zero daemon restart.
    select_tailscale_bin_and_state 0
    if [ -n "${ct_ts_bin}" ] && [ "${ct_ts_bin}" != "${ct_path_bin}" ]; then
      ct_ts_shim_dir="${IMP_TMP_DIR}/ts-bin"
      if ! mkdir -p "${ct_ts_shim_dir}" || ! ln -sf "${ct_ts_bin}" "${ct_ts_shim_dir}/tailscale"; then
        rm -rf "${ct_ts_shim_dir}"
        ct_ts_shim_dir=""
      fi
    fi

    case "${ct_state}" in
      NeedsLogin|NoState|Stopped)
        ct_key_path=""
        ct_key_tmp=""
        if [ -n "${ct_authkey_file}" ]; then
          validate_authkey_file "${ct_authkey_file}"
          ct_key_dir="$(cd "$(dirname "${ct_authkey_file}")" && pwd)"
          ct_key_path="${ct_key_dir}/$(basename "${ct_authkey_file}")"
        elif [ -n "${TAILSCALE_AUTHKEY:-}" ]; then
          ct_key_tmp="${IMP_TMP_DIR}/ts-authkey"
          (umask 077 && printf '%s\n' "${TAILSCALE_AUTHKEY}" > "${ct_key_tmp}")
          chmod 600 "${ct_key_tmp}"
          ct_key_path="${ct_key_tmp}"
        fi

        if [ -n "${ct_key_path}" ]; then
          log "Authenticating Tailscale from auth-key file (state: ${ct_state})..."
          ct_up_rc=0
          run_tailscale_up_with_key_file "${ct_interactive}" "${ct_key_path}" "${ct_ts_bin}" || ct_up_rc=$?
          if [ -n "${ct_key_tmp}" ]; then
            rm -f "${ct_key_tmp}"
          fi
          if [ "${ct_up_rc}" -ne 0 ]; then
            die "tailscale up failed (exit ${ct_up_rc}). Verify your auth key or operator permissions, run 'tailscale up' manually, then re-run 'imp up --tailscale'."
          fi
        elif [ "${ct_interactive}" = "1" ]; then
          log "Tailscale is not connected (state: ${ct_state}); running 'tailscale up'..."
          ct_up_rc=0
          "${ct_ts_bin}" up </dev/tty || ct_up_rc=$?
          if [ "${ct_up_rc}" -ne 0 ]; then
            if [ "${IMP_OS}" = "linux" ]; then
              die "tailscale up failed (exit ${ct_up_rc}). Run 'sudo tailscale up' (or grant operator access with 'sudo tailscale set --operator=\"\$USER\"'), then re-run 'imp up --tailscale'."
            fi
            die "tailscale up failed (exit ${ct_up_rc}). Run 'tailscale up', then re-run 'imp up --tailscale'."
          fi
        else
          # Fail fast without delegating to `imp up --tailscale`, which auto-runs
          # `tailscale up` on NeedsLogin/Stopped even without a TTY or auth key.
          if [ -n "${ct_ts_shim_dir}" ]; then
            rm -rf "${ct_ts_shim_dir}"
            ct_ts_shim_dir=""
          fi
          ct_up_cmd="tailscale up"
          if [ "${IMP_OS}" = "linux" ]; then
            ct_up_cmd="sudo tailscale up"
          fi
          ct_auth_suffix=""
          ct_safe_auth_url="$(clean_tailscale_auth_url "${ct_auth_url}")"
          if [ -n "${ct_safe_auth_url}" ]; then
            ct_auth_suffix=" (AuthURL: ${ct_safe_auth_url})"
          fi
          warn "For non-interactive login, re-run with --tailscale-authkey-file <PATH> or TAILSCALE_AUTHKEY (never pass raw keys as CLI flags)."
          if [ "${ct_state}" = "Stopped" ]; then
            die "Tailscale is currently stopped. Run '${ct_up_cmd}' to connect${ct_auth_suffix}, then re-run 'imp up --tailscale'."
          fi
          die "Tailscale is installed but not logged in (state: ${ct_state}). Run '${ct_up_cmd}' to authenticate${ct_auth_suffix}, then re-run 'imp up --tailscale'."
        fi
        ;;
    esac
  fi

  # Delegate Serve inspection, [ui] 0600 auth hardening, Funnel fail-closed,
  # MagicDNS/HTTPS hints, and idempotent `tailscale serve --bg` to `imp up --tailscale`.
  ct_err="${IMP_TMP_DIR}/ts_setup.err"
  ct_rc=0
  set -- up --tailscale
  if [ "${ct_has_init_only}" = "1" ]; then
    set -- "$@" --init-only
  else
    warn "installed imp (${IMP_INSTALLED_VERSION}) lacks 'imp up --init-only'; 'imp up --tailscale' may start a detached triad."
  fi
  if [ "${ct_port_set}" = "1" ]; then
    set -- "$@" --port "${ct_port}"
  fi
  if [ "${ct_https_port_set}" = "1" ] || [ "${ct_https_port}" != "${IMP_DEFAULT_HTTPS_PORT}" ]; then
    set -- "$@" --https-port "${ct_https_port}"
  fi
  if [ "${ct_auto}" = "1" ]; then
    ct_out="${IMP_TMP_DIR}/ts_setup.out"
    if [ -n "${ct_ts_shim_dir}" ]; then
      PATH="${ct_ts_shim_dir}:${PATH}" "${ct_imp_bin}" "$@" </dev/null >"${ct_out}" 2>"${ct_err}" || ct_rc=$?
      rm -rf "${ct_ts_shim_dir}"
    else
      "${ct_imp_bin}" "$@" </dev/null >"${ct_out}" 2>"${ct_err}" || ct_rc=$?
    fi
    if [ "${ct_rc}" -eq 0 ]; then
      if [ -s "${ct_out}" ]; then
        cat "${ct_out}"
      fi
      if [ -s "${ct_err}" ]; then
        cat "${ct_err}" >&2
      fi
      ct_url="$(sed -n 's|.*Tailscale HTTPS enabled: \(https://[^[:space:]]*\).*|\1|p' "${ct_out}" | head -n 1)"
      if [ -n "${ct_url}" ]; then
        log "Tailscale auto-configured (private HTTPS): ${ct_url} — run 'imp pair' to show a pairing QR code."
      else
        log "Tailscale auto-configured (private HTTPS) — run 'imp pair' to show a pairing QR code."
      fi
    else
      ct_alt_port=8443
      [ "${ct_https_port}" = "8443" ] && ct_alt_port=10000
      if grep -Fq 'is already mapped to' "${ct_err}"; then
        warn "Tailscale is running, but HTTPS port ${ct_https_port} is already in use; skipped automatic Tailscale setup (existing service untouched). Re-run with --tailscale-port ${ct_alt_port} (or 'imp up --tailscale --https-port ${ct_alt_port}')."
      elif grep -Fqi 'funnel is active' "${ct_err}"; then
        warn "Tailscale Funnel is active on HTTPS port ${ct_https_port}; skipped automatic Tailscale setup to avoid public exposure. Disable it with 'tailscale funnel --https=${ct_https_port} off' or re-run with --tailscale-port ${ct_alt_port}."
      elif [ "${IMP_OS}" = "linux" ] && grep -Eqi 'access denied|permission denied|operator' "${ct_err}"; then
        warn "Tailscale is running, but operator permission is required; skipped automatic Tailscale setup. Run 'sudo tailscale set --operator=\"\$USER\"', then 'imp up --tailscale'."
      elif grep -Eqi 'magicdns|https certificates|serve is not enabled|login\.tailscale\.com/admin/dns' "${ct_err}"; then
        warn "Tailscale is running, but MagicDNS or HTTPS Certificates are not enabled yet; skipped automatic Tailscale setup. Enable them at ${IMP_TAILSCALE_DNS_ADMIN_URL}, then run 'imp up --tailscale'."
      elif grep -Eqi 'not logged in|currently stopped' "${ct_err}"; then
        :
      else
        ct_reason="$(tr -d '\r' < "${ct_err}" | grep -v '^[[:space:]]*$' | head -n 1 || true)"
        warn "Skipped automatic Tailscale setup (${ct_reason:-exit ${ct_rc}}); local imp installation is ready. Run 'imp up --tailscale' for details."
      fi
    fi
    rm -f "${ct_out}" "${ct_err}"
    return 0
  fi

  if [ -n "${ct_ts_shim_dir}" ]; then
    PATH="${ct_ts_shim_dir}:${PATH}" "${ct_imp_bin}" "$@" 2>"${ct_err}" || ct_rc=$?
    rm -rf "${ct_ts_shim_dir}"
  else
    "${ct_imp_bin}" "$@" 2>"${ct_err}" || ct_rc=$?
  fi
  if [ -s "${ct_err}" ]; then
    cat "${ct_err}" >&2
  fi
  if [ "${ct_rc}" -ne 0 ]; then
    if grep -Fq 'is already mapped to' "${ct_err}"; then
      ct_alt_port=8443
      [ "${ct_https_port}" = "8443" ] && ct_alt_port=10000
      warn "Re-run with --tailscale-port ${ct_alt_port} (or 'imp up --tailscale --https-port ${ct_alt_port}') to keep the existing service untouched."
    elif grep -Eq 'not logged in|currently stopped' "${ct_err}"; then
      warn "For non-interactive login, re-run with --tailscale-authkey-file <PATH> or TAILSCALE_AUTHKEY (never pass raw keys as CLI flags)."
    fi
  fi
  rm -f "${ct_err}"
  return "${ct_rc}"
}

main() {
  m_version="${IMP_VERSION:-latest}"
  m_prefix="${IMP_PREFIX:-}"
  m_install_dir="${IMP_INSTALL_DIR:-}"
  m_src_dir="${IMP_SRC_DIR:-}"
  m_base_url="${IMP_RELEASE_BASE_URL:-}"
  m_port="${IMP_UI_PORT:-${IMP_PORT:-${IMP_DEFAULT_PORT}}}"
  m_https_port="${IMP_TAILSCALE_PORT:-${IMP_HTTPS_PORT:-${IMP_DEFAULT_HTTPS_PORT}}}"
  m_ts_authkey_file="${IMP_TAILSCALE_AUTHKEY_FILE:-}"
  m_ts_authkey_flag=0
  m_port_set=0
  m_https_port_set=0
  m_version_set=0
  m_prefix_set=0
  m_install_dir_set=0
  m_head=0
  m_from_source=0
  m_release_flag=0
  m_head_flag=0
  m_from_source_flag=0
  m_with_service=0
  m_with_tailscale=0
  m_no_tailscale=0
  m_pair=0
  m_dry_run=0
  m_skip_deps=0
  m_no_modify_path=0
  m_no_setup=0

  [ -n "${IMP_VERSION:-}" ] && m_version_set=1
  if [ -n "${IMP_UI_PORT:-}" ] || [ -n "${IMP_PORT:-}" ]; then
    m_port_set=1
  fi
  if [ -n "${IMP_TAILSCALE_PORT:-}" ] || [ -n "${IMP_HTTPS_PORT:-}" ]; then
    m_https_port_set=1
  fi
  [ -n "${m_prefix}" ] && m_prefix_set=1
  [ -n "${m_install_dir}" ] && m_install_dir_set=1
  case "${IMP_CHANNEL:-}" in
    ""|release) ;;
    head)
      m_head=1
      m_from_source=1
      ;;
    *)
      die "invalid IMP_CHANNEL '${IMP_CHANNEL}' (expected 'release' or 'head')"
      ;;
  esac
  if is_truthy "${IMP_HEAD:-}"; then
    m_head=1
    m_from_source=1
  fi
  if is_truthy "${IMP_FROM_SOURCE:-}"; then
    m_from_source=1
  fi
  if is_truthy "${IMP_WITH_SERVICE:-}"; then
    m_with_service=1
  fi
  if is_truthy "${IMP_TAILSCALE:-}" || is_truthy "${IMP_WITH_TAILSCALE:-}"; then
    m_with_tailscale=1
  fi
  if is_truthy "${IMP_NO_TAILSCALE:-}"; then
    m_no_tailscale=1
  fi
  if is_truthy "${IMP_PAIR:-}"; then
    m_pair=1
  fi
  if is_truthy "${IMP_DRY_RUN:-}"; then
    m_dry_run=1
  fi
  if is_truthy "${IMP_YES:-}"; then
    IMP_ASSUME_YES=1
  fi
  if is_truthy "${IMP_SKIP_DEPS:-}"; then
    m_skip_deps=1
  fi
  if is_truthy "${IMP_NO_MODIFY_PATH:-}"; then
    m_no_modify_path=1
  fi
  if is_truthy "${IMP_NO_SETUP:-}"; then
    m_no_setup=1
  fi

  while [ $# -gt 0 ]; do
    case "$1" in
      --version)
        [ $# -ge 2 ] || die "--version requires a value"
        m_version="$2"
        m_version_set=1
        shift 2
        ;;
      --version=*)
        m_version="${1#*=}"
        m_version_set=1
        shift
        ;;
      --prefix)
        [ $# -ge 2 ] || die "--prefix requires a value"
        [ -n "$2" ] || die "--prefix requires a non-empty path"
        m_prefix="$2"
        m_prefix_set=1
        shift 2
        ;;
      --prefix=*)
        m_prefix="${1#*=}"
        [ -n "${m_prefix}" ] || die "--prefix requires a non-empty path"
        m_prefix_set=1
        shift
        ;;
      --install-dir)
        [ $# -ge 2 ] || die "--install-dir requires a value"
        [ -n "$2" ] || die "--install-dir requires a non-empty path"
        m_install_dir="$2"
        m_install_dir_set=1
        shift 2
        ;;
      --install-dir=*)
        m_install_dir="${1#*=}"
        [ -n "${m_install_dir}" ] || die "--install-dir requires a non-empty path"
        m_install_dir_set=1
        shift
        ;;
      --release)
        m_release_flag=1
        m_head=0
        m_from_source=0
        shift
        ;;
      --head)
        m_head_flag=1
        m_head=1
        m_from_source=1
        shift
        ;;
      --channel)
        [ $# -ge 2 ] || die "--channel requires a value ('release' or 'head')"
        case "$2" in
          release) m_release_flag=1; m_head=0; m_from_source=0 ;;
          head) m_head_flag=1; m_head=1; m_from_source=1 ;;
          *) die "invalid --channel '$2' (expected 'release' or 'head')" ;;
        esac
        shift 2
        ;;
      --channel=*)
        m_ch_val="${1#*=}"
        case "${m_ch_val}" in
          release) m_release_flag=1; m_head=0; m_from_source=0 ;;
          head) m_head_flag=1; m_head=1; m_from_source=1 ;;
          *) die "invalid --channel '${m_ch_val}' (expected 'release' or 'head')" ;;
        esac
        shift
        ;;
      --src-dir)
        [ $# -ge 2 ] || die "--src-dir requires a value"
        [ -n "$2" ] || die "--src-dir requires a non-empty path"
        m_src_dir="$2"
        shift 2
        ;;
      --src-dir=*)
        m_src_dir="${1#*=}"
        [ -n "${m_src_dir}" ] || die "--src-dir requires a non-empty path"
        shift
        ;;
      --from-source)
        m_from_source_flag=1
        m_from_source=1
        shift
        ;;
      --with-service)
        m_with_service=1
        shift
        ;;
      --tailscale|--with-tailscale)
        m_with_tailscale=1
        shift
        ;;
      --no-tailscale)
        m_no_tailscale=1
        shift
        ;;
      --tailscale-port|--https-port)
        [ $# -ge 2 ] || die "$1 requires a value"
        m_https_port="$2"
        m_https_port_set=1
        shift 2
        ;;
      --tailscale-port=*|--https-port=*)
        m_https_port="${1#*=}"
        m_https_port_set=1
        shift
        ;;
      --tailscale-authkey-file)
        [ $# -ge 2 ] || die "--tailscale-authkey-file requires a value"
        [ -n "$2" ] || die "--tailscale-authkey-file requires a non-empty path"
        m_ts_authkey_file="$2"
        m_ts_authkey_flag=1
        shift 2
        ;;
      --tailscale-authkey-file=*)
        m_ts_authkey_file="${1#*=}"
        [ -n "${m_ts_authkey_file}" ] || die "--tailscale-authkey-file requires a non-empty path"
        m_ts_authkey_flag=1
        shift
        ;;
      --tailscale-authkey|--tailscale-authkey=*|--tailscale-auth-key|--tailscale-auth-key=*)
        die "refusing raw Tailscale auth key on the command line; use --tailscale-authkey-file <PATH> or TAILSCALE_AUTHKEY instead."
        ;;
      --pair)
        m_pair=1
        shift
        ;;
      --port|--ui-port)
        [ $# -ge 2 ] || die "$1 requires a value"
        m_port="$2"
        m_port_set=1
        shift 2
        ;;
      --port=*|--ui-port=*)
        m_port="${1#*=}"
        m_port_set=1
        shift
        ;;
      --dry-run)
        m_dry_run=1
        shift
        ;;
      -y|--yes)
        IMP_ASSUME_YES=1
        shift
        ;;
      --skip-deps)
        m_skip_deps=1
        shift
        ;;
      --no-modify-path)
        m_no_modify_path=1
        shift
        ;;
      --no-setup)
        m_no_setup=1
        shift
        ;;
      -h|--help)
        usage
        exit 0
        ;;
      *)
        die "unknown option '${1}' (run with --help for usage)"
        ;;
    esac
  done

  if [ "${m_prefix_set}" = "1" ] && [ "${m_install_dir_set}" = "1" ]; then
    die "--prefix and --install-dir are mutually exclusive (choose one)"
  fi
  if [ "${m_release_flag}" = "1" ] && { [ "${m_head_flag}" = "1" ] || [ "${m_from_source_flag}" = "1" ]; }; then
    die "--release and --head/--from-source are mutually exclusive (choose one channel)"
  fi
  if [ "${m_head}" = "1" ] && [ "${m_version_set}" = "1" ] && [ "${m_version}" != "latest" ]; then
    die "--head and --version are mutually exclusive (use --from-source --version <TAG> to build a tag)"
  fi
  if [ "${m_with_tailscale}" = "1" ] && [ "${m_no_tailscale}" = "1" ]; then
    die "--tailscale and --no-tailscale are mutually exclusive (choose one)"
  fi
  if [ "${m_ts_authkey_flag}" = "1" ] && [ "${m_with_tailscale}" = "0" ]; then
    die "--tailscale-authkey-file requires --tailscale"
  fi

  m_version="$(normalize_version "${m_version}")"
  m_port="$(validate_port "${m_port}")"
  m_https_port="$(validate_port "${m_https_port}")"

  if [ "${m_prefix_set}" = "1" ]; then
    m_prefix="$(strip_trailing_slashes "${m_prefix}")"
    if [ "${m_prefix}" = "/" ]; then
      m_install_dir="/bin"
    else
      m_install_dir="${m_prefix}/bin"
    fi
  elif [ -z "${m_install_dir}" ]; then
    [ -n "${HOME:-}" ] || die "HOME is unset; set --prefix, --install-dir, or IMP_INSTALL_DIR"
    m_install_dir="${HOME}/.local/bin"
  fi
  m_install_dir="$(strip_trailing_slashes "${m_install_dir}")"

  # Only send GITHUB_TOKEN/GH_TOKEN to api.github.com when using the default repo.
  m_auth_token=""
  m_src_auth_token=""
  m_use_gh_api=0
  if [ "${m_from_source}" = "1" ]; then
    if [ -z "${IMP_GIT_URL:-}" ] && [ -z "${IMP_SOURCE_ARCHIVE_URL:-}" ]; then
      m_src_auth_token="${GITHUB_TOKEN:-${GH_TOKEN:-}}"
    fi
    m_base_url="${m_base_url:-${IMP_DEFAULT_BASE_URL}}"
  elif [ -z "${m_base_url}" ]; then
    m_auth_token="${GITHUB_TOKEN:-${GH_TOKEN:-}}"
    if [ -n "${m_auth_token}" ]; then
      m_use_gh_api=1
    fi
    m_base_url="${IMP_DEFAULT_BASE_URL}"
  else
    m_base_url="$(strip_trailing_slashes "${m_base_url}")"
  fi

  m_need_http=0
  m_need_curl=0
  if [ "${m_from_source}" = "0" ]; then
    m_need_http=1
    if [ "${m_use_gh_api}" = "1" ]; then
      m_need_curl=1
    else
      case "${m_base_url}" in
        file://*) m_need_http=0 ;;
        https://*|http://*) m_need_http=1 ;;
        *) die "unsupported IMP_RELEASE_BASE_URL '${m_base_url}' (expected https://, http://, or file://)" ;;
      esac
    fi
  fi

  m_local_src=""
  if [ "${m_from_source}" = "1" ] && [ "${m_head}" = "0" ]; then
    m_local_src="$(detect_local_source_dir)"
  fi

  detect_platform
  resolve_user_paths
  if [ -z "${m_src_dir}" ]; then
    m_src_dir="${IMP_DEFAULT_SRC_DIR}"
  else
    m_src_dir="$(strip_trailing_slashes "${m_src_dir}")"
  fi

  if [ "${m_dry_run}" = "1" ]; then
    print_dry_run_plan \
      "${m_install_dir}" "${m_from_source}" "${m_local_src}" \
      "${m_version}" "${m_base_url}" "${m_port}" \
      "${m_with_service}" "${m_with_tailscale}" "${m_no_modify_path}" \
      "${m_https_port}" "${m_pair}" "${m_no_setup}" "${m_src_dir}" "${m_no_tailscale}"
    return 0
  fi

  if [ "${m_with_tailscale}" = "1" ] && [ -n "${m_ts_authkey_file}" ]; then
    validate_authkey_file "${m_ts_authkey_file}"
  fi

  if [ -n "${IMP_DISTRO}" ]; then
    log "Target platform: ${IMP_TARGET} (${IMP_DISTRO})"
  else
    log "Target platform: ${IMP_TARGET}"
  fi

  m_tmp_base="${TMPDIR:-/tmp}"
  m_tmp_base="$(strip_trailing_slashes "${m_tmp_base}")"
  IMP_TMP_DIR="$(mktemp -d "${m_tmp_base}/imp-install.XXXXXX")"
  trap cleanup EXIT
  trap 'cleanup; exit 129' HUP
  trap 'cleanup; exit 130' INT
  trap 'cleanup; exit 143' TERM

  if [ "${m_from_source}" = "1" ]; then
    ensure_build_prerequisites "${m_local_src}" "${m_src_auth_token}" "${m_skip_deps}"
  else
    ensure_prerequisites "${m_need_http}" "${m_need_curl}" "${m_skip_deps}"
  fi

  if [ "${m_from_source}" = "1" ]; then
    build_from_source_and_install "${m_local_src}" "${m_version}" "${m_install_dir}" "${m_src_auth_token}" "${m_src_dir}"
  else
    m_sums_path="${IMP_TMP_DIR}/SHA256SUMS"
    if [ "${m_use_gh_api}" = "1" ]; then
      download_release_via_github_api "${m_version}" "${m_auth_token}" "${m_sums_path}"
    else
      download_release_via_base_url "${m_base_url}" "${m_version}" "${m_sums_path}"
    fi
    verify_checksum "${m_sums_path}" "${IMP_ARCHIVE_NAME}" "${IMP_ARCHIVE_PATH}"
    extract_and_install "${IMP_ARCHIVE_PATH}" "${IMP_PKG_NAME}" "${m_install_dir}"
    IMP_INSTALLED_CHANNEL="release"
    IMP_INSTALLED_SOURCE_DIR=""
    IMP_INSTALLED_GIT_URL=""
  fi

  m_install_dir="$(cd "${m_install_dir}" && pwd)"
  m_imp_bin="${m_install_dir}/imp"

  log "Installed ${IMP_INSTALLED_VERSION} (${IMP_RESOLVED_VERSION}, ${IMP_TARGET}) to ${m_imp_bin}"
  if [ -n "${IMP_BUILD_SUMMARY}" ]; then
    log "Build summary: ${IMP_BUILD_SUMMARY}"
  fi
  # Snapshot config existence before init_user_config_state creates a starter file.
  resolve_user_paths
  m_had_config=0
  if has_existing_config; then
    m_had_config=1
  fi
  init_user_config_state "${m_imp_bin}" "${m_port}" "${m_port_set}"
  m_meta_version="${IMP_RESOLVED_VERSION}"
  if [ "${m_from_source}" = "1" ] && [ "${m_version}" != "latest" ]; then
    m_meta_version="${m_version}"
  fi
  write_install_metadata \
    "${IMP_INSTALLED_CHANNEL}" "${m_install_dir}" "${m_meta_version}" \
    "${m_base_url}" "${IMP_INSTALLED_SOURCE_DIR}" "${IMP_INSTALLED_GIT_URL}"
  configure_path "${m_install_dir}" "${m_no_modify_path}"

  # Run `up --tailscale --init-only` before `up --service` so `[ui]` auth_token, device_auth,
  # public_url, and trusted_proxies are persisted (0600) before the daemon starts
  # (auto-discovery is skipped on older pinned releases lacking `--init-only`).
  if [ "${m_with_tailscale}" = "1" ]; then
    configure_tailscale \
      "${m_imp_bin}" "${m_port}" "${m_port_set}" \
      "${m_https_port}" "${m_https_port_set}" "${m_ts_authkey_file}" "0"
  elif [ "${m_no_tailscale}" = "0" ] && [ "${m_no_setup}" = "0" ]; then
    configure_tailscale \
      "${m_imp_bin}" "${m_port}" "${m_port_set}" \
      "${m_https_port}" "${m_https_port_set}" "" "1"
  fi

  if [ "${m_with_service}" = "1" ]; then
    if ! supports_imp_setup "${m_imp_bin}"; then
      die "installed imp (${IMP_INSTALLED_VERSION}) does not include 'imp up --service'; install a newer release or re-run with --head or --from-source."
    fi
    # Tailscale was already configured (or explicitly skipped) above; suppress
    # `imp up --service`'s own auto-discovery via env (compatible with older
    # pinned releases lacking `--no-tailscale`, and not written to the unit) so
    # it neither overrides a custom --https-port with :443 nor bypasses
    # --no-tailscale / --no-setup.
    if [ "${m_port_set}" = "1" ]; then
      IMP_NO_TAILSCALE=1 "${m_imp_bin}" up --service --port "${m_port}"
    else
      IMP_NO_TAILSCALE=1 "${m_imp_bin}" up --service
    fi
  fi

  if [ "${m_pair}" = "1" ]; then
    if [ "${IMP_ASSUME_YES}" = "1" ] || [ ! -t 1 ]; then
      log "Skipping interactive 'imp pair' (--yes or non-TTY). Pair a phone or browser anytime with: imp pair"
    elif supports_imp_pair "${m_imp_bin}"; then
      "${m_imp_bin}" pair
    else
      warn "installed imp (${IMP_INSTALLED_VERSION}) does not include 'imp pair'; run 'imp pair' after upgrading."
    fi
  fi

  m_has_addons=0
  if [ "${m_with_service}" = "1" ] || [ "${m_with_tailscale}" = "1" ] || [ "${m_pair}" = "1" ]; then
    m_has_addons=1
  fi

  m_setup_unsupported=0
  if should_auto_run_setup "${m_had_config}" "${m_no_setup}" "${m_has_addons}"; then
    if supports_imp_guided_setup "${m_imp_bin}"; then
      # Remove installer temp files before handing off to interactive setup,
      # which may keep a foreground server running until Ctrl-C.
      cleanup
      IMP_TMP_DIR=""
      log "Starting first-time setup ('imp up --setup')..."
      m_setup_rc=0
      # Catch (rather than ignore) INT so execve resets SIGINT to SIG_DFL in
      # `imp up --setup` while letting the shell observe and propagate its exit code.
      trap ':' INT
      "${m_imp_bin}" up --setup </dev/tty || m_setup_rc=$?
      trap 'cleanup; exit 130' INT
      if [ "${m_setup_rc}" -ne 0 ]; then
        warn "'imp up --setup' exited with status ${m_setup_rc}; imp remains installed at ${m_imp_bin}. Run 'imp up --setup' to configure Impromptu."
        return "${m_setup_rc}"
      fi
      return 0
    fi
    m_setup_unsupported=1
    warn "installed imp (${IMP_INSTALLED_VERSION}) does not include guided 'imp up --setup'; run 'imp up --setup' after upgrading."
  fi

  if [ "${m_with_service}" = "0" ]; then
    m_banner_port="${m_port}"
    if [ "${m_port_set}" = "0" ]; then
      resolve_user_paths
      m_cfg_port="$(read_configured_ui_port "${IMP_CFG_PATH}")"
      [ -n "${m_cfg_port}" ] && m_banner_port="${m_cfg_port}"
    fi
    m_ts_extra=""
    if [ "${m_https_port}" != "${IMP_DEFAULT_HTTPS_PORT}" ]; then
      m_ts_extra=" --https-port ${m_https_port}"
    fi
    printf '\nStart the Impromptu server (web UI + state on http://127.0.0.1:%s):\n' "${m_banner_port}"
    if [ "${m_port_set}" = "1" ] && [ "${m_port}" != "${IMP_DEFAULT_PORT}" ]; then
      printf '  imp up --port %s\n' "${m_port}"
      printf '\nOptional local-hosting add-ons (run anytime):\n'
      printf '  imp up --service --port %s\n' "${m_port}"
      printf '  imp up --tailscale --port %s%s\n' "${m_port}" "${m_ts_extra}"
      printf '  imp pair\n'
    else
      printf '  imp up\n'
      printf '\nOptional local-hosting add-ons (run anytime):\n'
      printf '  imp up --service\n'
      printf '  imp up --tailscale%s\n' "${m_ts_extra}"
      printf '  imp pair\n'
    fi
  elif [ "${m_pair}" = "0" ]; then
    printf '\nPair a phone or desktop browser anytime with:\n'
    printf '  imp pair\n'
  fi

  if [ "${m_had_config}" = "1" ]; then
    log "Updated imp — run 'imp up --setup' to reconfigure."
  elif [ "${m_setup_unsupported}" = "0" ]; then
    log "Run 'imp up --setup' to configure Impromptu."
  fi
}

main "$@"
}
