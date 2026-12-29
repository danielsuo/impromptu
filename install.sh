#!/bin/sh
# Idempotent, POSIX-portable installer for the standalone Impromptu (`imp`) server.
#
# Usage:
#   curl -fsSL https://suo.is/imp | sh
#   curl -fsSL https://raw.githubusercontent.com/danielsuo/impromptu/main/install.sh | sh
#   curl -fsSL https://github.com/danielsuo/impromptu/releases/latest/download/install.sh | sh
#
# Environment overrides:
#   IMP_VERSION           Release tag (e.g. v0.4.0) or "latest" (default: latest)
#   IMP_INSTALL_DIR       Destination directory for `imp` (default: $HOME/.local/bin)
#   IMP_RELEASE_BASE_URL  Release base URL (default: https://github.com/danielsuo/impromptu/releases)
#                         Expects <base>/download/<tag>/<file> and <base>/latest/download/<file>
#   IMP_SKIP_DEPS         Set to 1/true to skip prerequisite installation
#   IMP_NO_MODIFY_PATH    Set to 1/true to skip updating shell profile PATH
#   IMP_NO_SETUP          Set to 1/true to skip automatic first-time `imp setup`
#   GITHUB_TOKEN/GH_TOKEN Optional token for private-repo GitHub API release downloads
#                         (used only when IMP_RELEASE_BASE_URL is unset; never placed in argv)

# Wrap the entire script so a truncated piped download never executes.
{
set -eu

IMP_REPO="danielsuo/impromptu"
IMP_DEFAULT_BASE_URL="https://github.com/${IMP_REPO}/releases"
IMP_DEFAULT_GIT_URL="https://github.com/${IMP_REPO}.git"
IMP_DEFAULT_BRANCH="main"
IMP_GITHUB_API_BASE="https://api.github.com/repos/${IMP_REPO}"
IMP_DEFAULT_PORT=7700
IMP_DEFAULT_HTTPS_PORT=443
IMP_MIN_GLIBC_MAJOR=2
IMP_MIN_GLIBC_MINOR=39

IMP_INVOKED_AS="${0:-}"
IMP_TMP_DIR=""
IMP_STAGED_BIN=""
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
  if [ -n "${IMP_TMP_DIR}" ] && [ -d "${IMP_TMP_DIR}" ]; then
    rm -rf "${IMP_TMP_DIR}" 2>/dev/null || true
  fi
}

usage() {
  cat <<EOF
Install the standalone Impromptu (imp) server binary and initialize local config/state
on macOS (arm64/x86_64) or Linux (x86_64/arm64), with strictly opt-in host add-ons.

Usage:
  install.sh [OPTIONS]

Core install options:
  --version <TAG>       Install a specific semver tag (e.g. v0.4.0) or "latest"
  --prefix <DIR>        Install prefix (installs binary to <DIR>/bin/imp; default: \$HOME/.local)
  --install-dir <DIR>   Exact binary directory (default: \$HOME/.local/bin; mutually exclusive with --prefix)
  --head                Fetch and build the latest ${IMP_DEFAULT_BRANCH} HEAD from GitHub with Cargo
                        (works before any release is cut, both piped and locally)
  --from-source         Build imp from source with Cargo (uses local checkout if run inside one,
                        otherwise fetches ${IMP_DEFAULT_BRANCH} HEAD or --version <TAG> from GitHub)
  --port <PORT>         Local loopback port for UI/service/Tailscale (1-65535; default: ${IMP_DEFAULT_PORT})
  --dry-run             Print planned actions without writing files or running host commands
  -y, --yes             Run non-interactively (assume yes; never block on interactive prompts)
  --skip-deps           Skip checking/installing host packages via package manager
  --no-modify-path      Do not update shell profile files to add install dir to PATH
  --no-setup            Skip automatic interactive 'imp setup' on first-time install
  -h, --help            Show this help message

Optional local-hosting add-ons (never enabled unless passed):
  --with-service        Install & start a user service (systemd --user on Linux, launchd on macOS)
                        serving imp ui + SQLite imp store on 127.0.0.1:<port>
  --with-tailscale      Configure private HTTPS access via 'tailscale serve --bg --https=<https-port> http://127.0.0.1:<port>'
                        (requires an installed, logged-in tailscale CLI; never downloads third-party binaries)
  --https-port <PORT>   Tailscale Serve HTTPS port forwarded to 'imp setup tailscale' (1-65535; default: ${IMP_DEFAULT_HTTPS_PORT})
  --pair                After install (and service startup if --with-service), run 'imp pair' on an interactive TTY
                        to render a mobile/PWA pairing QR and 8-char code (skipped on --yes or non-TTY)

Environment variables:
  IMP_VERSION           Same as --version (default: latest)
  IMP_PREFIX            Same as --prefix (installs to <DIR>/bin)
  IMP_INSTALL_DIR       Same as --install-dir (default: \$HOME/.local/bin)
  IMP_HEAD              Set to 1 or true to fetch and build remote ${IMP_DEFAULT_BRANCH} HEAD (same as --head)
  IMP_FROM_SOURCE       Set to 1 or true to build from source with Cargo (same as --from-source)
  IMP_SOURCE_DIR        Local Impromptu source checkout for --from-source (auto-detected when run locally)
  IMP_GIT_URL           Git clone URL when building remote source (default: ${IMP_DEFAULT_GIT_URL})
  IMP_SOURCE_ARCHIVE_URL  Optional .tar.gz source archive URL (https:// or file://) for --head/--from-source
  IMP_PORT              Same as --port (default: ${IMP_DEFAULT_PORT})
  IMP_HTTPS_PORT        Same as --https-port (default: ${IMP_DEFAULT_HTTPS_PORT})
  IMP_PAIR              Set to 1 or true to enable --pair after install on an interactive TTY
  IMP_RELEASE_BASE_URL  Override release base URL (default: ${IMP_DEFAULT_BASE_URL})
                        Supports https://, http://, and file:// using the layout:
                        <base>/download/<tag>/<asset> and <base>/latest/download/<asset>
  IMP_SKIP_DEPS         Set to 1 or true to skip package-manager prerequisite installs
  IMP_NO_MODIFY_PATH    Set to 1 or true to leave shell profiles untouched
  IMP_NO_SETUP          Set to 1 or true to skip automatic first-time 'imp setup'
  GITHUB_TOKEN          Optional GitHub token for private-repo downloads (or GH_TOKEN);
                        ignored when IMP_RELEASE_BASE_URL is set.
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
    linux) IMP_TARGET="${IMP_ARCH}-unknown-linux-gnu" ;;
    darwin) IMP_TARGET="${IMP_ARCH}-apple-darwin" ;;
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

detect_pkg_manager() {
  if [ "${IMP_OS}" = "darwin" ]; then
    if has_cmd brew; then
      printf 'brew\n'
      return 0
    fi
    printf '\n'
    return 0
  fi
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
    curl|tar|gzip|bash|git)
      printf '%s\n' "${mdp_dep}"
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
    mdps_out="$(append_unique "${mdps_out}" "${mdps_pkg}")"
  done
  printf '%s\n' "${mdps_out}"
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
    if [ -z "${ep_mgr}" ]; then
      if [ "${IMP_OS}" = "darwin" ]; then
        die "missing required prerequisites (${ep_req}) and Homebrew (brew) was not found. Install them manually (or install Homebrew from https://brew.sh) and re-run."
      fi
      die "missing required prerequisites (${ep_req}) and no supported package manager (apt-get, dnf, yum, pacman, apk) was found. Install them manually and re-run."
    fi
    ep_req_pkgs="$(map_deps_to_pkgs "${ep_mgr}" "${ep_req}")"
    if [ -z "${ep_req_pkgs}" ]; then
      die "missing required prerequisites (${ep_req}) with no package mapping for ${ep_mgr}. Install them manually or build from source: cargo build --release -p impromptu --bin imp"
    fi
    ep_hint="$(format_install_hint "${ep_mgr}" "${ep_req_pkgs}")"
    ep_allow_prompt=1
    if [ "${IMP_ASSUME_YES}" = "1" ]; then
      ep_allow_prompt=0
    fi
    ep_priv="$(resolve_priv_mode "${ep_mgr}" "${ep_allow_prompt}")"
    case "${ep_priv}" in
      direct|sudo-n|sudo-tty)
        log "Installing missing required prerequisites via ${ep_mgr}: ${ep_req_pkgs}"
        if ! install_pkg_list "${ep_mgr}" "${ep_priv}" "${ep_req_pkgs}"; then
          die "failed to install required prerequisites (${ep_req_pkgs}). Run manually and retry: ${ep_hint}"
        fi
        ;;
      brew-root)
        die "missing required prerequisites (${ep_req_pkgs}); refusing to run Homebrew as root. Re-run as a non-root user or run: ${ep_hint}"
        ;;
      no-sudo)
        die "missing required prerequisites (${ep_req_pkgs}), running as non-root without sudo. Run as root: ${ep_hint}"
        ;;
      sudo-unavail)
        die "missing required prerequisites (${ep_req_pkgs}), and non-interactive sudo is unavailable. Run with privileges: sudo sh -c '${ep_hint}'"
        ;;
    esac
    ep_still="$(collect_missing_required "${ep_need_http}" "${ep_need_curl}")"
    if [ -n "${ep_still}" ]; then
      die "required prerequisites are still missing after installation: ${ep_still}"
    fi
  fi

  if [ -n "${ep_opt}" ]; then
    if [ -z "${ep_mgr}" ]; then
      if [ "${IMP_OS}" = "darwin" ]; then
        warn "Skipping optional tools (${ep_opt}); install Xcode Command Line Tools (xcode-select --install) or Homebrew if you use git-backed plugins or workspaces."
      else
        warn "Skipping optional tools (${ep_opt}); no supported package manager detected (used for git plugins/workspaces, process inspection, and Linux unshare/prlimit sandboxing)."
      fi
      return 0
    fi
    ep_opt_pkgs="$(map_deps_to_pkgs "${ep_mgr}" "${ep_opt}")"
    if [ -z "${ep_opt_pkgs}" ]; then
      return 0
    fi
    ep_opt_hint="$(format_install_hint "${ep_mgr}" "${ep_opt_pkgs}")"
    # Never prompt for a sudo password solely for optional tools.
    ep_opt_priv="$(resolve_priv_mode "${ep_mgr}" "0")"
    case "${ep_opt_priv}" in
      direct|sudo-n)
        log "Installing optional runtime tools via ${ep_mgr}: ${ep_opt_pkgs}"
        if ! install_pkg_list "${ep_mgr}" "${ep_opt_priv}" "${ep_opt_pkgs}"; then
          warn "Could not install optional tools (${ep_opt_pkgs}); continuing. Install later with: ${ep_opt_hint}"
        fi
        ;;
      brew-root)
        warn "Skipping optional tools (${ep_opt_pkgs}); Homebrew cannot run as root. Install as a non-root user: ${ep_opt_hint}"
        ;;
      *)
        warn "Skipping optional tools (${ep_opt_pkgs}) without root/passwordless sudo. Install later if needed: ${ep_opt_hint}"
        ;;
    esac
  fi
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

write_curl_auth_config() {
  wcac_token="$1"
  wcac_path="$2"
  case "${wcac_token}" in
    ""|*[!A-Za-z0-9._~+/=-]*)
      die "GITHUB_TOKEN/GH_TOKEN contains unexpected characters"
      ;;
  esac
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

json_extract_tag_name() {
  jet_file="$1"
  tr -d '\r\n' < "${jet_file}" | awk '
    {
      if (match($0, /"tag_name"[[:space:]]*:[[:space:]]*"[^"]+"/)) {
        s = substr($0, RSTART, RLENGTH)
        sub(/^"tag_name"[[:space:]]*:[[:space:]]*"/, "", s)
        sub(/"$/, "", s)
        print s
        exit 0
      }
    }
  '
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
        dls_abs="$(cd "${dls_dir}" 2>/dev/null && pwd || true)"
        if is_impromptu_source_dir "${dls_abs}"; then
          printf '%s\n' "${dls_abs}"
          return 0
        fi
        dls_parent="$(cd "${dls_dir}/.." 2>/dev/null && pwd || true)"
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

build_from_source_and_install() {
  bfs_src="$1"
  bfs_version="$2"
  bfs_install_dir="$3"
  bfs_auth_token="$4"
  bfs_is_remote=0

  if ! has_cmd cargo && [ -n "${HOME:-}" ] && [ -x "${HOME}/.cargo/bin/cargo" ]; then
    PATH="${HOME}/.cargo/bin:${PATH}"
    export PATH
  fi
  if ! has_cmd cargo; then
    die "cargo was not found in PATH. Install a Rust toolchain from https://rustup.rs and re-run with --head or --from-source."
  fi
  bfs_cc_raw="${CC:-cc}"
  bfs_cc_bin="${bfs_cc_raw#"${bfs_cc_raw%%[![:space:]]*}"}"
  bfs_cc_bin="${bfs_cc_bin%%[[:space:]]*}"
  if [ -z "${bfs_cc_bin}" ] || ! has_cmd "${bfs_cc_bin}"; then
    if [ "${IMP_OS}" = "darwin" ]; then
      die "C compiler '${bfs_cc_bin:-cc}' was not found in PATH (required to compile bundled native dependencies). Run 'xcode-select --install' and re-run."
    fi
    die "C compiler '${bfs_cc_bin:-cc}' was not found in PATH (required to compile bundled native dependencies). Install a C toolchain (e.g. build-essential on Debian/Ubuntu, gcc on Fedora/Arch, or build-base on Alpine) and re-run."
  fi

  if [ -z "${bfs_src}" ]; then
    bfs_is_remote=1
    bfs_src="${IMP_TMP_DIR}/src"
    fetch_remote_source "${bfs_src}" "${bfs_version}" "${bfs_auth_token}"
  fi

  log "Building imp from source (${bfs_src})..."
  if [ -f "${bfs_src}/Cargo.lock" ]; then
    cargo build --release --locked --manifest-path "${bfs_src}/Cargo.toml" \
      -p impromptu --features ui --bin imp \
      || die "cargo build failed in ${bfs_src}"
  else
    cargo build --release --manifest-path "${bfs_src}/Cargo.toml" \
      -p impromptu --features ui --bin imp \
      || die "cargo build failed in ${bfs_src}"
  fi

  bfs_target_dir="${CARGO_TARGET_DIR:-${bfs_src}/target}"
  bfs_target_dir="$(strip_trailing_slashes "${bfs_target_dir}")"
  bfs_built="${bfs_target_dir}/release/imp"
  [ -f "${bfs_built}" ] || die "cargo build succeeded but binary was not found at ${bfs_built}"

  stage_and_install_bin "${bfs_built}" "${bfs_install_dir}" "built"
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
  IMP_STATE_DIR=""
  IMP_STORE_PATH=""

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
  fi

  if [ -n "${XDG_STATE_HOME:-}" ]; then
    IMP_STATE_DIR="$(strip_trailing_slashes "${XDG_STATE_HOME}")/impromptu"
  elif [ -n "${HOME:-}" ]; then
    IMP_STATE_DIR="$(strip_trailing_slashes "${HOME}")/.local/state/impromptu"
  fi
  if [ -n "${IMP_STATE_DIR}" ]; then
    IMP_STORE_PATH="${IMP_STATE_DIR}/store.db"
  fi
}

supports_imp_setup() {
  sis_bin="$1"
  "${sis_bin}" setup --help 2>/dev/null | grep -q 'tailscale'
}

supports_imp_guided_setup() {
  sigs_bin="$1"
  "${sigs_bin}" setup --help 2>/dev/null | grep -Fq -- '--non-interactive'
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

  if supports_imp_setup "${ics_imp_bin}"; then
    if [ "${ics_port_set}" = "1" ]; then
      "${ics_imp_bin}" setup init --port "${ics_port}"
    else
      "${ics_imp_bin}" setup init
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
# For private Tailscale HTTPS + mobile/PWA pairing, run 'imp setup tailscale'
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

  resolve_user_paths
  log "[dry-run] Target platform: ${IMP_TARGET}"
  if [ "${pdr_from_source}" = "1" ]; then
    if [ -n "${pdr_local_src}" ]; then
      log "[dry-run] Install source: cargo build --release --manifest-path ${pdr_local_src}/Cargo.toml -p impromptu --features ui --bin imp"
    else
      pdr_ref="${pdr_version}"
      [ "${pdr_ref}" = "latest" ] && pdr_ref="${IMP_DEFAULT_BRANCH}"
      if [ -n "${IMP_SOURCE_ARCHIVE_URL:-}" ]; then
        log "[dry-run] Install source: fetch ${IMP_SOURCE_ARCHIVE_URL} + cargo build --release -p impromptu --features ui --bin imp"
      else
        log "[dry-run] Install source: fetch ${IMP_GIT_URL:-${IMP_DEFAULT_GIT_URL}} (${pdr_ref} HEAD) + cargo build --release -p impromptu --features ui --bin imp"
      fi
    fi
  else
    log "[dry-run] Install source: prebuilt release (${pdr_version}) from ${pdr_base_url}"
  fi
  log "[dry-run] Binary destination: ${pdr_install_dir}/imp (verify with '${pdr_install_dir}/imp --version')"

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
      log "[dry-run] Optional add-on (service): install launchd LaunchAgent ${pdr_unit} -> http://127.0.0.1:${pdr_port} ('${pdr_install_dir}/imp setup service --port ${pdr_port}')"
    else
      pdr_unit="${IMP_CFG_BASE:-${HOME:-~}/.config}/systemd/user/impromptu.service"
      log "[dry-run] Optional add-on (service): install systemd --user unit ${pdr_unit} -> http://127.0.0.1:${pdr_port} ('${pdr_install_dir}/imp setup service --port ${pdr_port}')"
    fi
  fi
  if [ "${pdr_with_tailscale}" = "1" ]; then
    pdr_ts_url="https://<host>.<tailnet>.ts.net"
    if [ "${pdr_https_port}" != "${IMP_DEFAULT_HTTPS_PORT}" ]; then
      pdr_ts_url="${pdr_ts_url}:${pdr_https_port}"
    fi
    log "[dry-run] Optional add-on (tailscale): configure 'tailscale serve --bg --https=${pdr_https_port} http://127.0.0.1:${pdr_port}' -> ${pdr_ts_url}"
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
    log "[dry-run] Setup: run '${pdr_install_dir}/imp setup </dev/tty' (first-time interactive setup)"
  elif [ "${pdr_had_config}" = "1" ]; then
    log "[dry-run] Setup: skip automatic 'imp setup' (existing config)"
  else
    log "[dry-run] Setup: skip automatic 'imp setup' (non-interactive, CI, opt-out, or explicit add-ons)"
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

  if [ -f "${cp_profile}" ] && grep -Fqx -- "${cp_line}" "${cp_profile}"; then
    log "PATH entry already present in ${cp_profile}."
  else
    cp_parent="$(dirname "${cp_profile}")"
    if mkdir -p "${cp_parent}" 2>/dev/null && {
      { [ -e "${cp_profile}" ] && [ -w "${cp_profile}" ]; } ||
      { [ ! -e "${cp_profile}" ] && [ -w "${cp_parent}" ]; }
    }; then
      {
        if [ -s "${cp_profile}" ]; then
          printf '\n'
        fi
        printf '# Added by Impromptu installer\n%s\n' "${cp_line}"
      } >> "${cp_profile}"
      log "Added ${cp_dir} to PATH in ${cp_profile}."
    else
      warn "Could not update ${cp_profile}; add ${cp_dir} to PATH manually:"
      printf '  %s\n' "${cp_line}"
      return 0
    fi
  fi

  log "To use imp in your current shell, run:"
  printf '  %s\n' "${cp_line}"
}

main() {
  m_version="${IMP_VERSION:-latest}"
  m_prefix="${IMP_PREFIX:-}"
  m_install_dir="${IMP_INSTALL_DIR:-}"
  m_base_url="${IMP_RELEASE_BASE_URL:-}"
  m_port="${IMP_PORT:-${IMP_DEFAULT_PORT}}"
  m_https_port="${IMP_HTTPS_PORT:-${IMP_DEFAULT_HTTPS_PORT}}"
  m_port_set=0
  m_https_port_set=0
  m_version_set=0
  m_prefix_set=0
  m_install_dir_set=0
  m_head=0
  m_from_source=0
  m_with_service=0
  m_with_tailscale=0
  m_pair=0
  m_dry_run=0
  m_skip_deps=0
  m_no_modify_path=0
  m_no_setup=0

  [ -n "${IMP_VERSION:-}" ] && m_version_set=1
  [ -n "${IMP_PORT:-}" ] && m_port_set=1
  [ -n "${IMP_HTTPS_PORT:-}" ] && m_https_port_set=1
  [ -n "${m_prefix}" ] && m_prefix_set=1
  [ -n "${m_install_dir}" ] && m_install_dir_set=1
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
  if is_truthy "${IMP_WITH_TAILSCALE:-}"; then
    m_with_tailscale=1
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
      --head)
        m_head=1
        m_from_source=1
        shift
        ;;
      --from-source)
        m_from_source=1
        shift
        ;;
      --with-service)
        m_with_service=1
        shift
        ;;
      --with-tailscale)
        m_with_tailscale=1
        shift
        ;;
      --https-port)
        [ $# -ge 2 ] || die "--https-port requires a value"
        m_https_port="$2"
        m_https_port_set=1
        shift 2
        ;;
      --https-port=*)
        m_https_port="${1#*=}"
        m_https_port_set=1
        shift
        ;;
      --pair)
        m_pair=1
        shift
        ;;
      --port)
        [ $# -ge 2 ] || die "--port requires a value"
        m_port="$2"
        m_port_set=1
        shift 2
        ;;
      --port=*)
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
  if [ "${m_head}" = "1" ] && [ "${m_version_set}" = "1" ] && [ "${m_version}" != "latest" ]; then
    die "--head and --version are mutually exclusive (use --from-source --version <TAG> to build a tag)"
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

  if [ "${m_dry_run}" = "1" ]; then
    print_dry_run_plan \
      "${m_install_dir}" "${m_from_source}" "${m_local_src}" \
      "${m_version}" "${m_base_url}" "${m_port}" \
      "${m_with_service}" "${m_with_tailscale}" "${m_no_modify_path}" \
      "${m_https_port}" "${m_pair}" "${m_no_setup}"
    return 0
  fi

  log "Target platform: ${IMP_TARGET}"

  if [ "${m_from_source}" = "0" ]; then
    ensure_prerequisites "${m_need_http}" "${m_need_curl}" "${m_skip_deps}"
  fi

  m_tmp_base="${TMPDIR:-/tmp}"
  m_tmp_base="$(strip_trailing_slashes "${m_tmp_base}")"
  IMP_TMP_DIR="$(mktemp -d "${m_tmp_base}/imp-install.XXXXXX")"
  trap cleanup EXIT
  trap 'cleanup; exit 129' HUP
  trap 'cleanup; exit 130' INT
  trap 'cleanup; exit 143' TERM

  if [ "${m_from_source}" = "1" ]; then
    build_from_source_and_install "${m_local_src}" "${m_version}" "${m_install_dir}" "${m_src_auth_token}"
  else
    m_sums_path="${IMP_TMP_DIR}/SHA256SUMS"
    if [ "${m_use_gh_api}" = "1" ]; then
      download_release_via_github_api "${m_version}" "${m_auth_token}" "${m_sums_path}"
    else
      download_release_via_base_url "${m_base_url}" "${m_version}" "${m_sums_path}"
    fi
    verify_checksum "${m_sums_path}" "${IMP_ARCHIVE_NAME}" "${IMP_ARCHIVE_PATH}"
    extract_and_install "${IMP_ARCHIVE_PATH}" "${IMP_PKG_NAME}" "${m_install_dir}"
  fi

  m_install_dir="$(cd "${m_install_dir}" && pwd)"
  m_imp_bin="${m_install_dir}/imp"

  log "Installed ${IMP_INSTALLED_VERSION} (${IMP_RESOLVED_VERSION}, ${IMP_TARGET}) to ${m_imp_bin}"
  # Snapshot config existence before init_user_config_state creates a starter file.
  resolve_user_paths
  m_had_config=0
  if has_existing_config; then
    m_had_config=1
  fi
  init_user_config_state "${m_imp_bin}" "${m_port}" "${m_port_set}"
  configure_path "${m_install_dir}" "${m_no_modify_path}"

  # Run `setup tailscale` before `setup service` so `[ui]` auth_token, device_auth,
  # public_url, and trusted_proxies are persisted (0600) before the daemon starts.
  if [ "${m_with_tailscale}" = "1" ]; then
    if ! supports_imp_setup "${m_imp_bin}"; then
      die "installed imp (${IMP_INSTALLED_VERSION}) does not include 'imp setup tailscale'; install a newer release or re-run with --head or --from-source."
    fi
    if [ "${m_port_set}" = "1" ] && { [ "${m_https_port_set}" = "1" ] || [ "${m_https_port}" != "${IMP_DEFAULT_HTTPS_PORT}" ]; }; then
      "${m_imp_bin}" setup tailscale --port "${m_port}" --https-port "${m_https_port}"
    elif [ "${m_port_set}" = "1" ]; then
      "${m_imp_bin}" setup tailscale --port "${m_port}"
    elif [ "${m_https_port_set}" = "1" ] || [ "${m_https_port}" != "${IMP_DEFAULT_HTTPS_PORT}" ]; then
      "${m_imp_bin}" setup tailscale --https-port "${m_https_port}"
    else
      "${m_imp_bin}" setup tailscale
    fi
  fi

  if [ "${m_with_service}" = "1" ]; then
    if ! supports_imp_setup "${m_imp_bin}"; then
      die "installed imp (${IMP_INSTALLED_VERSION}) does not include 'imp setup service'; install a newer release or re-run with --head or --from-source."
    fi
    if [ "${m_port_set}" = "1" ]; then
      "${m_imp_bin}" setup service --port "${m_port}" --imp-bin "${m_imp_bin}"
    else
      "${m_imp_bin}" setup service --imp-bin "${m_imp_bin}"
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
      log "Starting first-time setup ('imp setup')..."
      m_setup_rc=0
      # Catch (rather than ignore) INT so execve resets SIGINT to SIG_DFL in
      # `imp setup` while letting the shell observe and propagate its exit code.
      trap ':' INT
      "${m_imp_bin}" setup </dev/tty || m_setup_rc=$?
      trap 'cleanup; exit 130' INT
      if [ "${m_setup_rc}" -ne 0 ]; then
        warn "'imp setup' exited with status ${m_setup_rc}; imp remains installed at ${m_imp_bin}. Run 'imp setup' to configure Impromptu."
        return "${m_setup_rc}"
      fi
      return 0
    fi
    m_setup_unsupported=1
    warn "installed imp (${IMP_INSTALLED_VERSION}) does not include guided 'imp setup'; run 'imp setup' after upgrading."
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
    printf '\nStart the Impromptu server (embedded web UI + Store on http://127.0.0.1:%s):\n' "${m_banner_port}"
    if [ "${m_port_set}" = "1" ] && [ "${m_port}" != "${IMP_DEFAULT_PORT}" ]; then
      printf '  imp ui --port %s\n' "${m_port}"
      printf '\nOptional local-hosting add-ons (run anytime):\n'
      printf '  imp setup service --port %s\n' "${m_port}"
      printf '  imp setup tailscale --port %s%s\n' "${m_port}" "${m_ts_extra}"
      printf '  imp pair\n'
    else
      printf '  imp ui\n'
      printf '\nOptional local-hosting add-ons (run anytime):\n'
      printf '  imp setup service\n'
      printf '  imp setup tailscale%s\n' "${m_ts_extra}"
      printf '  imp pair\n'
    fi
  elif [ "${m_pair}" = "0" ]; then
    printf '\nPair a phone or desktop browser anytime with:\n'
    printf '  imp pair\n'
  fi

  if [ "${m_had_config}" = "1" ]; then
    log "Updated imp — run 'imp setup' to reconfigure."
  elif [ "${m_setup_unsupported}" = "0" ]; then
    log "Run 'imp setup' to configure Impromptu."
  fi
}

main "$@"
}
