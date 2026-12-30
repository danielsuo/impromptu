#!/bin/sh
# Idempotent local & piped entrypoint forwarding to the single-source root `install.sh`.
#
# Supports all installer flags (--release, --head, --channel, --src-dir, --from-source,
# --dry-run, --prefix, --with-service, --tailscale/--with-tailscale, --no-tailscale,
# --tailscale-port/--https-port, --tailscale-authkey-file, --port/--ui-port,
# --yes, --version, --install-dir, --skip-deps, --no-modify-path, --no-setup),
# both locally (`./tools/scripts/install.sh ...`) and piped:
#   curl -fsSL https://suo.is/imp | sh -s -- ...
#   curl -fsSL https://raw.githubusercontent.com/danielsuo/impromptu/main/tools/scripts/install.sh | bash -s -- ...

# Wrap the entire script so a truncated piped download never executes.
{
set -eu

IMP_ENTRY_INVOKED_AS="${0:-}"
IMP_ENTRY_DEFAULT_URL="https://raw.githubusercontent.com/danielsuo/impromptu/main/install.sh"
IMP_ENTRY_TMP=""

entry_die() {
  printf '[imp-install] error: %s\n' "$*" >&2
  exit 1
}

entry_cleanup() {
  if [ -n "${IMP_ENTRY_TMP}" ] && [ -d "${IMP_ENTRY_TMP}" ]; then
    rm -rf "${IMP_ENTRY_TMP}" 2>/dev/null || true
  fi
}

entry_resolve_local() {
  case "${IMP_ENTRY_INVOKED_AS}" in
    */*)
      erl_dir="$(dirname "${IMP_ENTRY_INVOKED_AS}")"
      if [ -d "${erl_dir}" ]; then
        erl_root="$(if cd "${erl_dir}/../.." 2>/dev/null; then pwd; fi)"
        if [ -n "${erl_root}" ] && [ -f "${erl_root}/install.sh" ]; then
          printf '%s\n' "${erl_root}/install.sh"
          return 0
        fi
      fi
      ;;
  esac
  printf '\n'
}

entry_main() {
  em_local="$(entry_resolve_local)"
  if [ -n "${em_local}" ]; then
    exec sh "${em_local}" "$@"
  fi

  em_custom_url="${IMP_INSTALLER_URL:-}"
  em_url="${em_custom_url:-${IMP_ENTRY_DEFAULT_URL}}"
  em_tmp_base="${TMPDIR:-/tmp}"
  while [ "${em_tmp_base}" != "/" ] && [ "${em_tmp_base%/}" != "${em_tmp_base}" ]; do
    em_tmp_base="${em_tmp_base%/}"
  done
  IMP_ENTRY_TMP="$(mktemp -d "${em_tmp_base}/imp-install-entry.XXXXXX")"
  trap entry_cleanup EXIT
  trap 'entry_cleanup; exit 129' HUP
  trap 'entry_cleanup; exit 130' INT
  trap 'entry_cleanup; exit 143' TERM

  em_script="${IMP_ENTRY_TMP}/install.sh"
  case "${em_url}" in
    file://*)
      em_src="${em_url#file://}"
      [ -f "${em_src}" ] || entry_die "installer not found at ${em_src}"
      cp "${em_src}" "${em_script}"
      ;;
    https://*)
      em_tok=""
      if [ -z "${em_custom_url}" ]; then
        em_tok="${GITHUB_TOKEN:-${GH_TOKEN:-}}"
      fi
      if [ -n "${em_tok}" ]; then
        case "${em_tok}" in
          *[!A-Za-z0-9._~+/=-]*)
            entry_die "GITHUB_TOKEN/GH_TOKEN contains unexpected characters"
            ;;
        esac
      fi
      if command -v curl >/dev/null 2>&1; then
        if [ -n "${em_tok}" ]; then
          em_cfg="${IMP_ENTRY_TMP}/auth.cfg"
          (umask 077 && printf 'header = "Authorization: Bearer %s"\n' "${em_tok}" > "${em_cfg}")
          chmod 600 "${em_cfg}"
          curl -fsSL --config "${em_cfg}" -o "${em_script}" "${em_url}" \
            || entry_die "failed to fetch ${em_url}"
          rm -f "${em_cfg}"
        else
          curl -fsSL -o "${em_script}" "${em_url}" \
            || entry_die "failed to fetch ${em_url}"
        fi
      elif [ -z "${em_tok}" ] && command -v wget >/dev/null 2>&1; then
        wget -q -O "${em_script}" "${em_url}" \
          || entry_die "failed to fetch ${em_url}"
      else
        entry_die "curl is required to fetch ${em_url} when piped"
      fi
      ;;
    *)
      entry_die "unsupported IMP_INSTALLER_URL '${em_url}' (expected https:// or file://)"
      ;;
  esac

  if [ ! -s "${em_script}" ] || ! tail -n 3 "${em_script}" | grep -Fq 'main "$@"'; then
    entry_die "fetched installer from ${em_url} was empty or incomplete"
  fi
  sh "${em_script}" "$@"
}

entry_main "$@"
}
