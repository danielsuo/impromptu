#!/usr/bin/env bash
# Idempotent, 100% OSS-pure bootstrap, mirror, and launch helper for
# `impromptu_postgres_store` against ANY PostgreSQL 14+ endpoint (remote
# self-hosted, TLS + custom CA, Cloud SQL/RDS, pooled Neon/Supabase/PgBouncer
# with `direct_url` + `statement_cache_capacity = 0`) or an optional managed
# rootless local user-space `initdb`/`pg_ctl` instance (`--init-local`).
#
# Credential hygiene: passwords are NEVER accepted on CLI `argv` and NEVER
# written to `config.toml` or echoed to stdout/logs. Credentials travel solely
# through `IMP_POSTGRES_URL` / `IMP_POSTGRES_DIRECT_URL` (or a `0600` env file).
set -euo pipefail

usage() {
  cat <<'EOF'
Usage:
  postgres_store_ctl.sh <command> [options]

Commands:
  init              Initialize isolated state dir, config.toml, and (with
                    --init-local) a rootless local TLS+SCRAM PostgreSQL cluster.
  mirror            Stream a read-only SQLite store into the target PostgreSQL
                    endpoint via `impromptu-postgres-store mirror`.
  start             Launch an isolated Impromptu UI/agent instance backed by
                    the configured PostgreSQL endpoint.
  stop              Stop the isolated Impromptu instance (and local PostgreSQL
                    when --stop-pg or --all is passed).
  status            Show redacted endpoint, local PostgreSQL, and instance status.
  switch-endpoint   Update the 0600 env file from IMP_POSTGRES_URL (and optional
                    IMP_POSTGRES_DIRECT_URL) in the environment (never argv).
  cutover           Atomic, fail-closed SQLite -> PostgreSQL primary cutover
                    (forwards flags to `impromptu-postgres-store cutover`).
  rollback          One-command rollback to SQLite (`--mode reverse|snapshot`;
                    forwards flags to `impromptu-postgres-store rollback`).

Common Options:
  --state-dir <DIR>       Isolated state directory (default: $XDG_STATE_HOME/impromptu/postgres)
  --env-file <FILE>       0600 env file path (default: <state-dir>/postgres.env)
  --config <FILE>         Config file path (default: <state-dir>/config.toml)
  --schema <NAME>         PostgreSQL schema name (default: public)
  --scope <NAME>          Logical Store tenant scope (default: default)
  --sslmode <MODE>        TLS mode for [store.postgres] (disable|prefer|require|verify-ca|verify-full)
  --sslrootcert <PATH>    PEM CA bundle path (or 'system') for [store.postgres]
  --channel-binding <M>   SCRAM channel binding (disable|prefer|require)
  --stmt-cache <N>        [store.postgres].statement_cache_capacity (0 for tx poolers)
  --max-connections <N>   [store.postgres].max_connections (default: 10)
  --listen <true|false>   [store.postgres].listen toggle
  --poll-ms <N>           [store.postgres].poll_ms catch-up interval

Local PostgreSQL Options (`init --init-local`):
  --init-local            Provision a rootless user-space PostgreSQL cluster
                          on 127.0.0.1 with SCRAM-SHA-256 + TLS.
  --pg-bin-dir <DIR>      Directory containing initdb, pg_ctl, and psql.
  --pg-port <PORT>        Loopback TCP port for local PostgreSQL (default: $PG_PORT or 55432)
  --pg-user <USER>        PostgreSQL role name (default: impromptu)
  --pg-db <DB>            Application database name (default: impromptu)
  --extra-db <DB>         Additional database to create (repeatable)

Mirror Options (`mirror`):
  --source-store <PATH>   Source SQLite store.db (opened strictly read-only)
  --batch-size <N>        Cursor page / write batch size (default: 500)
  --dry-run               Compare parity without mutating PostgreSQL
  --redact-secrets        Scrub secrets/passwords from mirrored payloads
  --include-blobs         Also mirror files under <source>/blobs/
  --json                  Emit pure JSON MirrorReport on stdout

Launch Options (`start` / `stop` / `switch-endpoint`):
  --bin <PATH>            Host binary (default: $IMP_HOST_BIN or `imp`)
  --mode <ui|agent>       `ui` runs `<bin> ui ...`; `agent` runs `<bin> --ui ... run --keep-alive`
  --bind <ADDR>           UI bind address (default: 127.0.0.1)
  --ui-port <PORT>        UI listen port (default: $IMP_UI_PORT or 7703)
  --principal <ID>        Agent principal for --mode agent (default: lead)
  --role <ROLE>           Agent role for --mode agent (default: lead)
  --model <MODEL>         Optional model override for --mode agent
  --extra-config <FILE>   Optional TOML fragment appended to generated config.toml
  --foreground            Run Impromptu in the foreground (default: background daemon)
  --stop-pg | --all       Also stop the local managed PostgreSQL cluster
  --restart               Restart the Impromptu instance after switch-endpoint
  -h | --help             Show this help
EOF
}

die() {
  printf 'postgres_store_ctl: error: %s\n' "$*" >&2
  exit 1
}

redact_uri() {
  local raw="$1"
  _IMP_RAW_URI="${raw}" python3 - <<'PY'
import os, re, urllib.parse
def scrub(s: str) -> str:
    s = re.sub(r'([A-Za-z][A-Za-z0-9+.-]*://[^/@:\s]*):([^/@\s]*)@', r'\1:<redacted>@', s)
    s = re.sub(r'([?&](?:password|passwd)=)[^&#\s]+', r'\1<redacted>', s, flags=re.I)
    def scrub_direct(m: re.Match[str]) -> str:
        prefix, val = m.group(1), m.group(2)
        dec = urllib.parse.unquote(val)
        red = scrub(dec)
        if red == dec:
            return m.group(0)
        return prefix + (red if ("://" in val and "%" not in val) else "<redacted>")
    return re.sub(r'([?&]direct_url=)([^&#\s]*)', scrub_direct, s, flags=re.I)
print(scrub(os.environ.get("_IMP_RAW_URI", "")))
PY
}

validate_ident() {
  local label="$1" val="$2"
  [[ "${val}" =~ ^[A-Za-z_][A-Za-z0-9_]*$ ]] || die "invalid ${label} '${val}'"
}

validate_port() {
  local label="$1" val="$2"
  [[ "${val}" =~ ^[0-9]+$ ]] && (( val >= 1 && val <= 65535 )) || die "invalid ${label} '${val}'"
}

validate_uint() {
  local label="$1" val="$2"
  [[ "${val}" =~ ^[0-9]+$ ]] || die "invalid ${label} '${val}' (expected non-negative integer)"
}

abs_path() {
  local p="$1"
  if [[ "${p}" == /* ]]; then
    printf '%s\n' "${p}"
  else
    printf '%s/%s\n' "$(pwd -P)" "${p}"
  fi
}

discover_pg_bin_dir() {
  local explicit="${1:-}"
  if [[ -n "${explicit}" ]]; then
    [[ -x "${explicit}/initdb" && -x "${explicit}/pg_ctl" && -x "${explicit}/psql" ]] \
      || die "pg-bin-dir '${explicit}' missing initdb/pg_ctl/psql"
    printf '%s\n' "${explicit}"
    return 0
  fi
  if [[ -n "${PG_BIN_DIR:-}" && -x "${PG_BIN_DIR}/initdb" && -x "${PG_BIN_DIR}/pg_ctl" && -x "${PG_BIN_DIR}/psql" ]]; then
    printf '%s\n' "${PG_BIN_DIR}"
    return 0
  fi
  if command -v initdb >/dev/null 2>&1 && command -v pg_ctl >/dev/null 2>&1 && command -v psql >/dev/null 2>&1; then
    dirname "$(command -v initdb)"
    return 0
  fi
  local cand
  local -a brew_dirs=()
  if command -v brew >/dev/null 2>&1; then
    local brew_prefix
    brew_prefix="$(brew --prefix 2>/dev/null || true)"
    if [[ -n "${brew_prefix}" ]]; then
      brew_dirs+=("${brew_prefix}/opt"/postgresql*/bin)
    fi
  fi
  for cand in \
    "${HOME}/.local/opt"/postgresql*/bin \
    "${HOME}/.linuxbrew/opt"/postgresql*/bin \
    ${brew_dirs[@]+"${brew_dirs[@]}"} \
    /opt/homebrew/opt/postgresql*/bin \
    /usr/local/opt/postgresql*/bin \
    /usr/lib/postgresql/*/bin; do
    if [[ -x "${cand}/initdb" && -x "${cand}/pg_ctl" && -x "${cand}/psql" ]]; then
      printf '%s\n' "${cand}"
      return 0
    fi
  done
  die "could not locate PostgreSQL binaries (initdb, pg_ctl, psql); pass --pg-bin-dir or set PG_BIN_DIR"
}

discover_pg_store_bin() {
  if [[ -n "${IMP_POSTGRES_STORE_BIN:-}" && -x "${IMP_POSTGRES_STORE_BIN}" ]]; then
    printf '%s\n' "${IMP_POSTGRES_STORE_BIN}"
    return 0
  fi
  if command -v impromptu-postgres-store >/dev/null 2>&1; then
    command -v impromptu-postgres-store
    return 0
  fi
  if [[ -x "${HOME}/.cargo/bin/impromptu-postgres-store" ]]; then
    printf '%s\n' "${HOME}/.cargo/bin/impromptu-postgres-store"
    return 0
  fi
  die "could not locate impromptu-postgres-store; install it on PATH or set IMP_POSTGRES_STORE_BIN"
}

discover_sqlite_store_bin() {
  if [[ -n "${IMP_STORE_BIN:-}" && -x "${IMP_STORE_BIN}" ]]; then
    printf '%s\n' "${IMP_STORE_BIN}"
    return 0
  fi
  if command -v impromptu-store >/dev/null 2>&1; then
    command -v impromptu-store
    return 0
  fi
  if [[ -x "${HOME}/.cargo/bin/impromptu-store" ]]; then
    printf '%s\n' "${HOME}/.cargo/bin/impromptu-store"
    return 0
  fi
  return 1
}

# Run psql with credentials supplied strictly via PG* environment variables
# (zero passwords in process argv).
run_psql_env() {
  local pg_bin="$1" host="$2" port="$3" user="$4" db="$5" sslmode="$6" sslrootcert="$7" pw="$8"
  shift 8
  PGHOST="${host}" \
  PGPORT="${port}" \
  PGUSER="${user}" \
  PGDATABASE="${db}" \
  PGPASSWORD="${pw}" \
  PGSSLMODE="${sslmode}" \
  PGSSLROOTCERT="${sslrootcert}" \
  "${pg_bin}/psql" -X -v ON_ERROR_STOP=1 "$@"
}

extract_env_url_password() {
  local url="$1"
  _IMP_RAW_URI="${url}" python3 - <<'PY'
import os, urllib.parse
u = urllib.parse.urlsplit(os.environ.get("_IMP_RAW_URI", ""))
print(urllib.parse.unquote(u.password or ""))
PY
}

generate_local_tls_certs() {
  local cert_dir="$1"
  umask 077
  mkdir -p "${cert_dir}"
  chmod 0700 "${cert_dir}"
  if [[ -f "${cert_dir}/ca.crt" && -f "${cert_dir}/server.crt" && -f "${cert_dir}/server.key" ]]; then
    return 0
  fi
  command -v openssl >/dev/null 2>&1 || die "openssl is required to generate local TLS certificates"
  local cnf="${cert_dir}/san.cnf"
  cat > "${cnf}" <<'EOF'
[req]
distinguished_name = dn
[dn]
CN = localhost
[v3_ca]
basicConstraints = critical,CA:TRUE
keyUsage = critical,keyCertSign,cRLSign
subjectKeyIdentifier = hash
[v3_server]
basicConstraints = critical,CA:FALSE
keyUsage = critical,digitalSignature,keyEncipherment
extendedKeyUsage = serverAuth
subjectAltName = DNS:localhost,IP:127.0.0.1
EOF
  openssl req -x509 -newkey rsa:2048 -nodes -days 825 \
    -keyout "${cert_dir}/ca.key" -out "${cert_dir}/ca.crt" \
    -subj "/CN=Impromptu Local PostgreSQL CA" \
    -config "${cnf}" -extensions v3_ca >/dev/null 2>&1
  openssl req -newkey rsa:2048 -nodes \
    -keyout "${cert_dir}/server.key" -out "${cert_dir}/server.csr" \
    -subj "/CN=localhost" >/dev/null 2>&1
  openssl x509 -req -in "${cert_dir}/server.csr" \
    -CA "${cert_dir}/ca.crt" -CAkey "${cert_dir}/ca.key" -CAcreateserial \
    -out "${cert_dir}/server.crt" -days 825 \
    -extfile "${cnf}" -extensions v3_server >/dev/null 2>&1
  rm -f "${cert_dir}/server.csr" "${cnf}" "${cert_dir}/ca.srl"
  chmod 0600 "${cert_dir}/ca.key" "${cert_dir}/server.key"
  chmod 0644 "${cert_dir}/ca.crt" "${cert_dir}/server.crt"
}

format_env_kv() {
  local key="$1" val="$2"
  if [[ "${val}" == *$'\n'* || "${val}" == *$'\r'* ]]; then
    die "env value for ${key} must not contain newlines"
  fi
  if [[ "${val}" != *"'"* && "${val}" != *\\* ]]; then
    printf "%s='%s'\n" "${key}" "${val}"
  else
    local esc="${val//\\/\\\\}"
    esc="${esc//\"/\\\"}"
    esc="${esc//\$/\\\$}"
    esc="${esc//\`/\\\`}"
    printf '%s="%s"\n' "${key}" "${esc}"
  fi
}

source_env_file_strict() {
  local env_file="$1"
  [[ ! -L "${env_file}" ]] || die "env file must not be a symlink: ${env_file}"
  local mode
  if mode="$(stat -c '%a' "${env_file}" 2>/dev/null || stat -f '%Lp' "${env_file}" 2>/dev/null)"; then
    if [[ "${mode}" != "600" && "${mode}" != "400" ]]; then
      die "env file '${env_file}' has insecure mode ${mode} (expected 0600; run chmod 0600)"
    fi
  fi
  set -a
  # shellcheck disable=SC1090
  source "${env_file}"
  set +a
}

write_env_file_0600() {
  local env_file="$1" url="$2" direct_url="$3" pg_bin="${4:-}" pg_port="${5:-}" pg_user="${6:-}" pg_db="${7:-}" ca_cert="${8:-}"
  umask 077
  local tmp="${env_file}.tmp.$$"
  {
    printf '# Mode 0600 — systemd EnvironmentFile= compatible (no `export`).\n'
    printf '# Keep out of VCS, config.toml, argv, and UI responses.\n'
    format_env_kv IMP_POSTGRES_URL "${url}"
    if [[ -n "${direct_url}" ]]; then
      format_env_kv IMP_POSTGRES_DIRECT_URL "${direct_url}"
    fi
    if [[ -n "${IMP_POSTGRES_STORE_BIN:-}" ]]; then
      format_env_kv IMP_POSTGRES_STORE_BIN "${IMP_POSTGRES_STORE_BIN}"
    fi
    if [[ -n "${IMP_STORE_BIN:-}" ]]; then
      format_env_kv IMP_STORE_BIN "${IMP_STORE_BIN}"
    fi
    if [[ -n "${pg_bin}" ]]; then
      format_env_kv PG_BIN_DIR "${pg_bin}"
      format_env_kv PG_PORT "${pg_port}"
      format_env_kv PG_USER "${pg_user}"
      format_env_kv PG_DB "${pg_db}"
      format_env_kv PG_CA_CERT "${ca_cert}"
    fi
  } > "${tmp}"
  chmod 0600 "${tmp}"
  mv -f "${tmp}" "${env_file}"
}

load_env_preserving_caller() {
  local env_file="$1"
  local caller_url="${IMP_POSTGRES_URL:-}"
  local caller_direct_set="${IMP_POSTGRES_DIRECT_URL+1}"
  local caller_direct="${IMP_POSTGRES_DIRECT_URL:-}"
  local caller_pg_bin="${IMP_POSTGRES_STORE_BIN:-}"
  local caller_store_bin="${IMP_STORE_BIN:-}"
  if [[ -f "${env_file}" ]]; then
    source_env_file_strict "${env_file}"
  fi
  if [[ -n "${caller_url}" ]]; then
    export IMP_POSTGRES_URL="${caller_url}"
    # Avoid leaving a stale LISTEN direct URL pointing at the previous endpoint
    # when the caller repoints IMP_POSTGRES_URL alone.
    if [[ -z "${caller_direct_set}" ]]; then
      unset IMP_POSTGRES_DIRECT_URL || true
    fi
  fi
  if [[ -n "${caller_direct_set}" ]]; then
    if [[ -n "${caller_direct}" ]]; then
      export IMP_POSTGRES_DIRECT_URL="${caller_direct}"
    else
      unset IMP_POSTGRES_DIRECT_URL || true
    fi
  fi
  if [[ -n "${caller_pg_bin}" ]]; then
    export IMP_POSTGRES_STORE_BIN="${caller_pg_bin}"
  fi
  if [[ -n "${caller_store_bin}" ]]; then
    export IMP_STORE_BIN="${caller_store_bin}"
  fi
}

write_isolated_config() {
  local cfg_file="$1"
  local auth_dir="$2"
  local bind_addr="$3"
  local ui_port="$4"
  local schema="$5"
  local scope="$6"
  local sslmode="$7"
  local sslrootcert="$8"
  local channel_binding="$9"
  local stmt_cache="${10}"
  local max_conns="${11}"
  local listen_flag="${12}"
  local poll_ms="${13}"
  local extra_cfg="${14}"

  umask 077
  local tmp="${cfg_file}.tmp.$$"
  {
    cat <<EOF
# Isolated PostgreSQL-backed Impromptu configuration.
# Zero credentials are stored here; export IMP_POSTGRES_URL (and optional
# IMP_POSTGRES_DIRECT_URL) via a 0600 env file or process environment.
# Background automation (flywheel, cron, task_dispatch, supervisor spawning) is
# fenced off by default so mirrored stores never double-dispatch workers or
# post external messages.

[store]
backend = "postgres"

[store.postgres]
schema = "${schema}"
scope = "${scope}"
max_connections = ${max_conns}
EOF
    if [[ -n "${sslmode}" ]]; then
      printf 'sslmode = "%s"\n' "${sslmode}"
    fi
    if [[ -n "${sslrootcert}" ]]; then
      printf 'sslrootcert = "%s"\n' "${sslrootcert}"
    fi
    if [[ -n "${channel_binding}" ]]; then
      printf 'channel_binding = "%s"\n' "${channel_binding}"
    fi
    if [[ -n "${stmt_cache}" ]]; then
      printf 'statement_cache_capacity = %s\n' "${stmt_cache}"
    fi
    if [[ -n "${listen_flag}" ]]; then
      printf 'listen = %s\n' "${listen_flag}"
    fi
    if [[ -n "${poll_ms}" ]]; then
      printf 'poll_ms = %s\n' "${poll_ms}"
    fi
    cat <<EOF

[ui]
bind = "${bind_addr}"
port = ${ui_port}
auth_dir = "${auth_dir}"
developer_mode = true
hot_reload = false
EOF
    if [[ "${bind_addr}" != "127.0.0.1" && "${bind_addr}" != "localhost" && "${bind_addr}" != "::1" ]]; then
      printf 'allow_remote = true\n'
    fi
    cat <<'EOF'

[plugins.flywheel]
enabled = false

# `flywheel` declares an agent-scoped group matching its package name, so also
# disable its store-scoped groups explicitly to prevent mirrored cleanup/hooks.
[plugins.landing_gate]
enabled = false

[plugins.cleanup]
enabled = false

[plugins.flywheel_channel]
enabled = false

[plugins.shift_left]
enabled = false

[plugins.cron]
enabled = false

[plugins.feedback]
enabled = false

[plugins.spare_quota]
enabled = false

[plugins.task_organize]
enabled = false

[swarm.task_dispatch]
enabled = false

[swarm.supervisor]
dispatch_tasks = false
watchdog = false
can_spawn = false
EOF
    if [[ -n "${extra_cfg}" ]]; then
      [[ -f "${extra_cfg}" ]] || die "--extra-config file not found: ${extra_cfg}"
      printf '\n# Appended from %s\n' "${extra_cfg}"
      cat "${extra_cfg}"
      printf '\n'
    fi
  } > "${tmp}"
  chmod 0600 "${tmp}"
  mv -f "${tmp}" "${cfg_file}"
}

run_detached_cmd() {
  local unit_prefix="$1"
  shift
  if command -v systemd-run >/dev/null 2>&1 \
    && systemd-run --user --scope --unit="${unit_prefix}-probe-$$" true >/dev/null 2>&1; then
    systemd-run --user --scope --unit="${unit_prefix}-$$" "$@"
  else
    "$@"
  fi
}

ensure_local_pg_running() {
  local state_dir="$1"
  local pgdata="${state_dir}/pgdata"
  [[ -f "${pgdata}/PG_VERSION" ]] || return 0
  local pg_bin
  pg_bin="$(discover_pg_bin_dir "${PG_BIN_DIR_ARG:-}")"
  if ! "${pg_bin}/pg_ctl" -D "${pgdata}" status >/dev/null 2>&1; then
    run_detached_cmd "imp-pg-cluster" \
      "${pg_bin}/pg_ctl" -D "${pgdata}" -l "${state_dir}/postgres.log" -w start >/dev/null
  fi
}

clear_inherited_parent_session_env() {
  unset IMP_STORE_SOCKET IMP_STORE_SOCKET_BACKEND IMP_STORE_AUTH_TOKEN \
    IMP_STORE_ADMIN_TOKEN IMP_STORE_AUTH_SCOPE IMP_STORE_TARGET \
    IMP_STORE_SCOPE IMP_STORE_PATH IMP_STORE_PLUGIN_ROOTS \
    IMP_CONFIG IMP_CONFIG_PATH IMP_SWARM_CONFIG IMP_DIE_WITH_PARENT \
    IMP_PARENT_AGENT_ID \
    IMP_POOL_LIFECYCLE IMP_POOL_ROLE IMP_POOL_TRACE_ID IMP_TASK_ID \
    IMP_SCOPE_ID IMP_SCOPE_KIND IMP_AGENT_TYPE IMP_SESSION_ID \
    IMP_WORKSPACE_ID IMP_WORKSPACE_PATH IMP_FILE_SCOPES IMP_SPAWN_DEPTH \
    IMP_ATTEMPT IMP_ROUND IMP_SEAT IMP_TIER || true
}

cmd="${1:-}"
if [[ -z "${cmd}" || "${cmd}" == "-h" || "${cmd}" == "--help" ]]; then
  usage
  exit 0
fi
shift

if [[ "${cmd}" == "cutover" || "${cmd}" == "rollback" ]]; then
  clear_inherited_parent_session_env
  pg_store_bin="$(discover_pg_store_bin)"
  if [[ -z "${IMP_STORE_BIN:-}" ]]; then
    if sqlite_bin="$(discover_sqlite_store_bin 2>/dev/null)"; then
      export IMP_STORE_BIN="${sqlite_bin}"
    fi
  fi
  exec "${pg_store_bin}" "${cmd}" "$@"
fi

STATE_DIR="${XDG_STATE_HOME:-${HOME}/.local/state}/impromptu/postgres"
ENV_FILE=""
CONFIG_FILE=""
SCHEMA="public"
SCHEMA_SET=0
SCOPE="default"
SCOPE_SET=0
SSLMODE=""
SSLROOTCERT=""
CHANNEL_BINDING=""
STMT_CACHE=""
MAX_CONNECTIONS="10"
LISTEN_FLAG=""
POLL_MS=""
INIT_LOCAL=0
PG_BIN_DIR_ARG=""
PG_PORT_ARG="${PG_PORT:-55432}"
PG_USER_ARG="impromptu"
PG_DB_ARG="impromptu"
EXTRA_DBS=()
SOURCE_STORE=""
BATCH_SIZE="500"
DRY_RUN=0
REDACT_SECRETS=0
INCLUDE_BLOBS=0
JSON_OUT=0
HOST_BIN="${IMP_HOST_BIN:-imp}"
LAUNCH_MODE="ui"
BIND_ADDR="127.0.0.1"
UI_PORT="${IMP_UI_PORT:-7703}"
PRINCIPAL="lead"
ROLE="lead"
MODEL_OVERRIDE=""
EXTRA_CONFIG=""
FOREGROUND=0
STOP_PG=0
RESTART_AFTER=0

need_arg() {
  (( $2 >= 2 )) || die "option '$1' requires a value"
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --state-dir) need_arg "$1" $#; STATE_DIR="$2"; shift 2 ;;
    --env-file) need_arg "$1" $#; ENV_FILE="$2"; shift 2 ;;
    --config) need_arg "$1" $#; CONFIG_FILE="$2"; shift 2 ;;
    --schema) need_arg "$1" $#; SCHEMA="$2"; SCHEMA_SET=1; shift 2 ;;
    --scope) need_arg "$1" $#; SCOPE="$2"; SCOPE_SET=1; shift 2 ;;
    --sslmode) need_arg "$1" $#; SSLMODE="$2"; shift 2 ;;
    --sslrootcert) need_arg "$1" $#; SSLROOTCERT="$2"; shift 2 ;;
    --channel-binding) need_arg "$1" $#; CHANNEL_BINDING="$2"; shift 2 ;;
    --stmt-cache) need_arg "$1" $#; STMT_CACHE="$2"; shift 2 ;;
    --max-connections) need_arg "$1" $#; MAX_CONNECTIONS="$2"; shift 2 ;;
    --listen) need_arg "$1" $#; LISTEN_FLAG="$2"; shift 2 ;;
    --poll-ms) need_arg "$1" $#; POLL_MS="$2"; shift 2 ;;
    --init-local) INIT_LOCAL=1; shift ;;
    --pg-bin-dir) need_arg "$1" $#; PG_BIN_DIR_ARG="$2"; shift 2 ;;
    --pg-port) need_arg "$1" $#; PG_PORT_ARG="$2"; shift 2 ;;
    --pg-user) need_arg "$1" $#; PG_USER_ARG="$2"; shift 2 ;;
    --pg-db) need_arg "$1" $#; PG_DB_ARG="$2"; shift 2 ;;
    --extra-db) need_arg "$1" $#; EXTRA_DBS+=("$2"); shift 2 ;;
    --source-store) need_arg "$1" $#; SOURCE_STORE="$2"; shift 2 ;;
    --batch-size) need_arg "$1" $#; BATCH_SIZE="$2"; shift 2 ;;
    --dry-run) DRY_RUN=1; shift ;;
    --redact-secrets) REDACT_SECRETS=1; shift ;;
    --include-blobs) INCLUDE_BLOBS=1; shift ;;
    --json) JSON_OUT=1; shift ;;
    --bin) need_arg "$1" $#; HOST_BIN="$2"; shift 2 ;;
    --mode) need_arg "$1" $#; LAUNCH_MODE="$2"; shift 2 ;;
    --bind) need_arg "$1" $#; BIND_ADDR="$2"; shift 2 ;;
    --ui-port) need_arg "$1" $#; UI_PORT="$2"; shift 2 ;;
    --principal) need_arg "$1" $#; PRINCIPAL="$2"; shift 2 ;;
    --role) need_arg "$1" $#; ROLE="$2"; shift 2 ;;
    --model) need_arg "$1" $#; MODEL_OVERRIDE="$2"; shift 2 ;;
    --extra-config) need_arg "$1" $#; EXTRA_CONFIG="$2"; shift 2 ;;
    --foreground) FOREGROUND=1; shift ;;
    --stop-pg|--all) STOP_PG=1; shift ;;
    --restart) RESTART_AFTER=1; shift ;;
    -h|--help) usage; exit 0 ;;
    *) die "unknown option: $1" ;;
  esac
done

STATE_DIR="$(abs_path "${STATE_DIR}")"
ENV_FILE="$(abs_path "${ENV_FILE:-${STATE_DIR}/postgres.env}")"
CONFIG_FILE="$(abs_path "${CONFIG_FILE:-${STATE_DIR}/config.toml}")"

do_init() {
  validate_ident "schema" "${SCHEMA}"
  [[ "${SCOPE}" =~ ^[A-Za-z0-9._:-]{1,256}$ ]] \
    || die "invalid scope '${SCOPE}' (expected 1..256 chars of [A-Za-z0-9._:-])"
  validate_port "ui-port" "${UI_PORT}"
  validate_uint "max-connections" "${MAX_CONNECTIONS}"
  (( MAX_CONNECTIONS >= 1 )) || die "max-connections must be >= 1"
  [[ -z "${STMT_CACHE}" ]] || validate_uint "stmt-cache" "${STMT_CACHE}"
  [[ -z "${POLL_MS}" ]] || validate_uint "poll-ms" "${POLL_MS}"
  if [[ -n "${LISTEN_FLAG}" && "${LISTEN_FLAG}" != "true" && "${LISTEN_FLAG}" != "false" ]]; then
    die "invalid listen '${LISTEN_FLAG}' (expected true or false)"
  fi
  if [[ -n "${SSLMODE}" ]]; then
    case "${SSLMODE}" in
      disable|prefer|require|verify-ca|verify-full) ;;
      *) die "invalid sslmode '${SSLMODE}'" ;;
    esac
  fi
  if [[ -n "${CHANNEL_BINDING}" ]]; then
    case "${CHANNEL_BINDING}" in
      disable|prefer|require) ;;
      *) die "invalid channel-binding '${CHANNEL_BINDING}'" ;;
    esac
  fi
  local auth_dir="${STATE_DIR}/auth"
  umask 077
  mkdir -p "${STATE_DIR}" "${auth_dir}"
  chmod 0700 "${STATE_DIR}" "${auth_dir}"

  if [[ "${INIT_LOCAL}" == "1" ]]; then
    validate_ident "pg-user" "${PG_USER_ARG}"
    validate_ident "pg-db" "${PG_DB_ARG}"
    validate_port "pg-port" "${PG_PORT_ARG}"
    local pg_bin pgdata cert_dir sock_dir pw
    pg_bin="$(discover_pg_bin_dir "${PG_BIN_DIR_ARG}")"
    pgdata="${STATE_DIR}/pgdata"
    cert_dir="${STATE_DIR}/certs"
    sock_dir="${STATE_DIR}/run"
    mkdir -p "${sock_dir}"
    chmod 0700 "${sock_dir}"

    generate_local_tls_certs "${cert_dir}"

    if [[ -f "${ENV_FILE}" ]]; then
      source_env_file_strict "${ENV_FILE}"
      pw="$(extract_env_url_password "${IMP_POSTGRES_URL:-}")"
      [[ -n "${pw}" ]] || die "existing ${ENV_FILE} has no password for local cluster"
    else
      if command -v openssl >/dev/null 2>&1; then
        pw="$(openssl rand -hex 24)"
      else
        pw="$(od -An -N24 -tx1 /dev/urandom | tr -d ' \n')"
      fi
    fi

    if [[ ! -f "${pgdata}/PG_VERSION" ]]; then
      local pwfile="${STATE_DIR}/.initdb-pw.$$"
      printf '%s\n' "${pw}" > "${pwfile}"
      chmod 0600 "${pwfile}"
      if ! "${pg_bin}/initdb" \
        -D "${pgdata}" \
        -U "${PG_USER_ARG}" \
        --auth-host=scram-sha-256 \
        --auth-local=scram-sha-256 \
        --pwfile="${pwfile}" \
        --encoding=UTF8 \
        --locale=C >"${STATE_DIR}/initdb.log" 2>&1; then
        rm -f "${pwfile}"
        cat "${STATE_DIR}/initdb.log" >&2
        die "initdb failed"
      fi
      rm -f "${pwfile}"
    fi

    cat > "${pgdata}/postgresql.auto.conf" <<EOF
listen_addresses = '127.0.0.1'
port = ${PG_PORT_ARG}
unix_socket_directories = '${sock_dir}'
ssl = on
ssl_cert_file = '${cert_dir}/server.crt'
ssl_key_file = '${cert_dir}/server.key'
ssl_ca_file = '${cert_dir}/ca.crt'
password_encryption = 'scram-sha-256'
max_connections = 100
shared_buffers = '256MB'
work_mem = '16MB'
maintenance_work_mem = '128MB'
synchronous_commit = on
log_connections = off
log_disconnections = off
EOF
    cat > "${pgdata}/pg_hba.conf" <<'EOF'
# TYPE    DATABASE  USER  ADDRESS       METHOD
local     all       all                 scram-sha-256
hostssl   all       all   127.0.0.1/32  scram-sha-256
hostnossl all       all   127.0.0.1/32  reject
EOF
    chmod 0600 "${pgdata}/postgresql.auto.conf" "${pgdata}/pg_hba.conf"

    ensure_local_pg_running "${STATE_DIR}"

    local db exists
    for db in "${PG_DB_ARG}" ${EXTRA_DBS[@]+"${EXTRA_DBS[@]}"}; do
      validate_ident "database" "${db}"
      exists="$(run_psql_env "${pg_bin}" 127.0.0.1 "${PG_PORT_ARG}" "${PG_USER_ARG}" postgres verify-full "${cert_dir}/ca.crt" "${pw}" -tAc "SELECT 1 FROM pg_database WHERE datname='${db}'")"
      if [[ "${exists}" != "1" ]]; then
        run_psql_env "${pg_bin}" 127.0.0.1 "${PG_PORT_ARG}" "${PG_USER_ARG}" postgres verify-full "${cert_dir}/ca.crt" "${pw}" -c "CREATE DATABASE \"${db}\" OWNER \"${PG_USER_ARG}\";" >/dev/null
      fi
    done

    # Carry sslmode + sslrootcert inside IMP_POSTGRES_URL so config.toml stays
    # portable when repointing IMP_POSTGRES_URL to an arbitrary remote endpoint
    # (unless the caller explicitly passes --sslmode / --sslrootcert).
    local local_url="postgres://${PG_USER_ARG}:${pw}@127.0.0.1:${PG_PORT_ARG}/${PG_DB_ARG}?sslmode=verify-full&sslrootcert=${cert_dir}/ca.crt"
    write_env_file_0600 "${ENV_FILE}" "${local_url}" "${local_url}" "${pg_bin}" "${PG_PORT_ARG}" "${PG_USER_ARG}" "${PG_DB_ARG}" "${cert_dir}/ca.crt"
  else
    load_env_preserving_caller "${ENV_FILE}"
    [[ -n "${IMP_POSTGRES_URL:-}" ]] \
      || die "IMP_POSTGRES_URL must be exported (or pass --init-local to provision a local PostgreSQL cluster)"
    [[ "${IMP_POSTGRES_URL}" =~ ^[Pp][Oo][Ss][Tt][Gg][Rr][Ee][Ss]([Qq][Ll])?:// ]] \
      || die "IMP_POSTGRES_URL must start with postgres:// or postgresql://"
    write_env_file_0600 "${ENV_FILE}" "${IMP_POSTGRES_URL}" "${IMP_POSTGRES_DIRECT_URL:-}"
  fi

  write_isolated_config \
    "${CONFIG_FILE}" "${auth_dir}" "${BIND_ADDR}" "${UI_PORT}" "${SCHEMA}" "${SCOPE}" \
    "${SSLMODE}" "${SSLROOTCERT}" "${CHANNEL_BINDING}" "${STMT_CACHE}" \
    "${MAX_CONNECTIONS}" "${LISTEN_FLAG}" "${POLL_MS}" "${EXTRA_CONFIG}"

  load_env_preserving_caller "${ENV_FILE}"
  printf 'initialized state_dir=%s config=%s env_file=%s target=%s\n' \
    "${STATE_DIR}" "${CONFIG_FILE}" "${ENV_FILE}" "$(redact_uri "${IMP_POSTGRES_URL}")"
}

do_mirror() {
  [[ -n "${SOURCE_STORE}" ]] || die "mirror requires --source-store <PATH>"
  [[ -f "${SOURCE_STORE}" ]] || die "source SQLite store not found: ${SOURCE_STORE}"
  load_env_preserving_caller "${ENV_FILE}"
  [[ -n "${IMP_POSTGRES_URL:-}" ]] || die "IMP_POSTGRES_URL is not set (run init or export IMP_POSTGRES_URL)"
  ensure_local_pg_running "${STATE_DIR}"

  local pg_store_bin
  pg_store_bin="$(discover_pg_store_bin)"
  if [[ -z "${IMP_STORE_BIN:-}" ]]; then
    local sqlite_bin
    if sqlite_bin="$(discover_sqlite_store_bin)"; then
      export IMP_STORE_BIN="${sqlite_bin}"
    fi
  fi

  local args=("mirror" "--source-store" "${SOURCE_STORE}" "--batch-size" "${BATCH_SIZE}")
  if [[ -f "${CONFIG_FILE}" ]]; then
    args=("--config" "${CONFIG_FILE}" "${args[@]}")
  fi
  if [[ "${SCHEMA_SET}" == "1" ]]; then
    validate_ident "schema" "${SCHEMA}"
    args+=("--schema" "${SCHEMA}")
  fi
  if [[ "${SCOPE_SET}" == "1" ]]; then
    args+=("--scope" "${SCOPE}")
  fi
  [[ "${DRY_RUN}" == "1" ]] && args+=("--dry-run")
  [[ "${REDACT_SECRETS}" == "1" ]] && args+=("--redact-secrets")
  [[ "${INCLUDE_BLOBS}" == "1" ]] && args+=("--include-blobs")
  [[ "${JSON_OUT}" == "1" ]] && args+=("--json")

  exec "${pg_store_bin}" "${args[@]}"
}

do_start() {
  validate_port "ui-port" "${UI_PORT}"
  load_env_preserving_caller "${ENV_FILE}"
  [[ -n "${IMP_POSTGRES_URL:-}" ]] || die "IMP_POSTGRES_URL is not set (run init or export IMP_POSTGRES_URL)"
  [[ -f "${CONFIG_FILE}" ]] || die "config file not found: ${CONFIG_FILE} (run init first)"
  ensure_local_pg_running "${STATE_DIR}"

  clear_inherited_parent_session_env
  local pg_store_bin=""
  if pg_store_bin="$(discover_pg_store_bin 2>/dev/null)"; then
    export IMP_POSTGRES_STORE_BIN="${pg_store_bin}"
  fi
  export IMP_CONFIG_PATH="${CONFIG_FILE}"
  export XDG_STATE_HOME="${STATE_DIR}/xdg_state"
  export IMP_STATE_DIR="${XDG_STATE_HOME}/impromptu"
  umask 077
  mkdir -p "${XDG_STATE_HOME}" "${IMP_STATE_DIR}" "${STATE_DIR}/auth"
  chmod 0700 "${XDG_STATE_HOME}" "${IMP_STATE_DIR}" "${STATE_DIR}/auth"

  local pid_file="${STATE_DIR}/impromptu.pid"
  if [[ -f "${pid_file}" ]]; then
    local old_pid
    old_pid="$(cat "${pid_file}" 2>/dev/null || true)"
    if [[ -n "${old_pid}" ]] && kill -0 "${old_pid}" 2>/dev/null; then
      printf 'already running pid=%s port=%s target=%s\n' \
        "${old_pid}" "${UI_PORT}" "$(redact_uri "${IMP_POSTGRES_URL}")"
      return 0
    fi
    rm -f "${pid_file}"
  fi

  local cmd_args=()
  case "${LAUNCH_MODE}" in
    ui)
      cmd_args=("${HOST_BIN}" "--config" "${CONFIG_FILE}" "ui" "--bind" "${BIND_ADDR}" "--port" "${UI_PORT}")
      ;;
    agent)
      cmd_args=("${HOST_BIN}" "--principal" "${PRINCIPAL}" "--role" "${ROLE}" "--ui" "--ui-port" "${UI_PORT}" "--config" "${CONFIG_FILE}")
      if [[ -n "${MODEL_OVERRIDE}" ]]; then
        cmd_args+=("--model" "${MODEL_OVERRIDE}")
      fi
      cmd_args+=("run" "--keep-alive")
      ;;
    *)
      die "invalid --mode '${LAUNCH_MODE}' (expected ui or agent)"
      ;;
  esac

  if [[ "${FOREGROUND}" == "1" ]]; then
    exec "${cmd_args[@]}"
  fi

  local log_file="${STATE_DIR}/impromptu.log"
  local unit_file="${STATE_DIR}/impromptu.unit"
  local pid=""
  umask 077
  : > "${log_file}"
  chmod 0600 "${log_file}"
  if command -v systemd-run >/dev/null 2>&1 \
    && systemd-run --user --scope --unit="imp-pg-ui-probe-$$" true >/dev/null 2>&1; then
    local unit_name="imp-pg-ui-${UI_PORT}-$$"
    local launch_env="${STATE_DIR}/.launch.env.$$"
    write_env_file_0600 "${launch_env}" "${IMP_POSTGRES_URL}" "${IMP_POSTGRES_DIRECT_URL:-}"
    if ! systemd-run --user --unit="${unit_name}" \
      --working-directory="${STATE_DIR}" \
      --property=KillMode=control-group \
      --property=StandardOutput="append:${log_file}" \
      --property=StandardError="append:${log_file}" \
      --collect \
      /usr/bin/env \
        "IMP_CONFIG_PATH=${IMP_CONFIG_PATH}" \
        "XDG_STATE_HOME=${XDG_STATE_HOME}" \
        "IMP_STATE_DIR=${IMP_STATE_DIR}" \
        "PATH=${PATH}" \
        bash -c 'f="$1"; shift; set -a; source "$f"; set +a; rm -f "$f"; exec "$@"' _ "${launch_env}" "${cmd_args[@]}" >/dev/null 2>&1; then
      rm -f "${launch_env}"
      die "failed to launch systemd user unit ${unit_name}"
    fi
    printf '%s\n' "${unit_name}" > "${unit_file}"
    chmod 0600 "${unit_file}"
    local w
    for w in $(seq 1 20); do
      pid="$(systemctl --user show -p MainPID --value "${unit_name}.service" 2>/dev/null || true)"
      if [[ -n "${pid}" && "${pid}" != "0" ]]; then
        break
      fi
      sleep 0.1
    done
  elif command -v setsid >/dev/null 2>&1; then
    setsid "${cmd_args[@]}" >>"${log_file}" 2>&1 </dev/null &
    pid=$!
  else
    nohup "${cmd_args[@]}" >>"${log_file}" 2>&1 </dev/null &
    pid=$!
  fi
  if [[ -z "${pid}" || "${pid}" == "0" ]]; then
    tail -n 30 "${log_file}" >&2 || true
    die "failed to determine launched impromptu PID"
  fi
  printf '%s\n' "${pid}" > "${pid_file}"
  chmod 0600 "${pid_file}"

  local i
  for i in $(seq 1 60); do
    if ! kill -0 "${pid}" 2>/dev/null; then
      tail -n 40 "${log_file}" >&2 || true
      die "impromptu exited during startup (see ${log_file})"
    fi
    if curl -fsS "http://127.0.0.1:${UI_PORT}/healthz" >/dev/null 2>&1; then
      printf 'started pid=%s url=http://127.0.0.1:%s target=%s log=%s\n' \
        "${pid}" "${UI_PORT}" "$(redact_uri "${IMP_POSTGRES_URL}")" "${log_file}"
      return 0
    fi
    sleep 0.5
  done
  tail -n 40 "${log_file}" >&2 || true
  die "timed out waiting for http://127.0.0.1:${UI_PORT}/healthz"
}

do_stop() {
  local unit_file="${STATE_DIR}/impromptu.unit"
  if [[ -f "${unit_file}" ]] && command -v systemctl >/dev/null 2>&1; then
    local u
    u="$(cat "${unit_file}" 2>/dev/null || true)"
    if [[ -n "${u}" ]]; then
      if systemctl --user stop "${u}.service" >/dev/null 2>&1; then
        printf 'stopped impromptu unit=%s\n' "${u}"
      fi
    fi
    rm -f "${unit_file}"
  fi
  local pid_file="${STATE_DIR}/impromptu.pid"
  if [[ -f "${pid_file}" ]]; then
    local pid
    pid="$(cat "${pid_file}" 2>/dev/null || true)"
    if [[ -n "${pid}" ]] && kill -0 "${pid}" 2>/dev/null; then
      kill "${pid}" 2>/dev/null || true
      local i
      for i in $(seq 1 30); do
        kill -0 "${pid}" 2>/dev/null || break
        sleep 0.2
      done
      if kill -0 "${pid}" 2>/dev/null; then
        kill -9 "${pid}" 2>/dev/null || true
      fi
      printf 'stopped impromptu pid=%s\n' "${pid}"
    fi
    rm -f "${pid_file}"
  fi

  if [[ "${STOP_PG}" == "1" && -f "${STATE_DIR}/pgdata/PG_VERSION" ]]; then
    load_env_preserving_caller "${ENV_FILE}"
    local pg_bin
    pg_bin="$(discover_pg_bin_dir "${PG_BIN_DIR_ARG}")"
    if "${pg_bin}/pg_ctl" -D "${STATE_DIR}/pgdata" status >/dev/null 2>&1; then
      "${pg_bin}/pg_ctl" -D "${STATE_DIR}/pgdata" -m fast -w stop >/dev/null
      printf 'stopped local postgres pgdata=%s\n' "${STATE_DIR}/pgdata"
    fi
  fi
}

do_status() {
  load_env_preserving_caller "${ENV_FILE}"
  local pg_state="external"
  if [[ -f "${STATE_DIR}/pgdata/PG_VERSION" ]]; then
    local pg_bin
    pg_bin="$(discover_pg_bin_dir "${PG_BIN_DIR_ARG}" 2>/dev/null || true)"
    if [[ -n "${pg_bin}" ]] && "${pg_bin}/pg_ctl" -D "${STATE_DIR}/pgdata" status >/dev/null 2>&1; then
      pg_state="running"
    else
      pg_state="stopped"
    fi
  fi
  local imp_state="stopped"
  local pid=""
  if [[ -f "${STATE_DIR}/impromptu.pid" ]]; then
    pid="$(cat "${STATE_DIR}/impromptu.pid" 2>/dev/null || true)"
    if [[ -n "${pid}" ]] && kill -0 "${pid}" 2>/dev/null; then
      imp_state="running(pid=${pid})"
    fi
  fi
  local redacted="<unset>"
  if [[ -n "${IMP_POSTGRES_URL:-}" ]]; then
    redacted="$(redact_uri "${IMP_POSTGRES_URL}")"
  fi
  printf 'state_dir=%s local_pg=%s impromptu=%s target=%s\n' \
    "${STATE_DIR}" "${pg_state}" "${imp_state}" "${redacted}"
}

do_switch_endpoint() {
  [[ -n "${IMP_POSTGRES_URL:-}" ]] \
    || die "export IMP_POSTGRES_URL in the environment before calling switch-endpoint (never pass secrets in argv)"
  [[ "${IMP_POSTGRES_URL}" =~ ^[Pp][Oo][Ss][Tt][Gg][Rr][Ee][Ss]([Qq][Ll])?:// ]] \
    || die "IMP_POSTGRES_URL must start with postgres:// or postgresql://"
  umask 077
  mkdir -p "${STATE_DIR}"
  chmod 0700 "${STATE_DIR}"
  local prev_pg_bin="" prev_pg_port="" prev_pg_user="" prev_pg_db="" prev_ca=""
  if [[ -f "${ENV_FILE}" ]]; then
    local saved_url="${IMP_POSTGRES_URL}" saved_direct="${IMP_POSTGRES_DIRECT_URL:-}"
    source_env_file_strict "${ENV_FILE}"
    prev_pg_bin="${PG_BIN_DIR:-}"
    prev_pg_port="${PG_PORT:-}"
    prev_pg_user="${PG_USER:-}"
    prev_pg_db="${PG_DB:-}"
    prev_ca="${PG_CA_CERT:-}"
    export IMP_POSTGRES_URL="${saved_url}"
    if [[ -n "${saved_direct}" ]]; then
      export IMP_POSTGRES_DIRECT_URL="${saved_direct}"
    else
      unset IMP_POSTGRES_DIRECT_URL || true
    fi
  fi
  write_env_file_0600 "${ENV_FILE}" "${IMP_POSTGRES_URL}" "${IMP_POSTGRES_DIRECT_URL:-}" \
    "${prev_pg_bin}" "${prev_pg_port}" "${prev_pg_user}" "${prev_pg_db}" "${prev_ca}"
  printf 'updated env_file=%s target=%s\n' "${ENV_FILE}" "$(redact_uri "${IMP_POSTGRES_URL}")"
  if [[ "${RESTART_AFTER}" == "1" ]]; then
    do_stop
    do_start
  fi
}

case "${cmd}" in
  init) do_init ;;
  mirror) do_mirror ;;
  start|launch) do_start ;;
  stop) do_stop ;;
  status) do_status ;;
  switch-endpoint) do_switch_endpoint ;;
  *) die "unknown command '${cmd}' (expected init, mirror, start, stop, status, switch-endpoint, cutover, or rollback)" ;;
esac
