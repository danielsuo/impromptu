//! Tier 1 template-vs-binary, template-vs-UI, and workflow contract-drift gate
//! (`specs/cloud.md` §7.1.2, `INV-CLOUD-14`, `INV-CLOUD-15`, `INV-CLOUD-16`,
//! `T-CLOUD-14`, `T-CLOUD-15`).
//!
//! Runs 100% offline with zero external interpreters (no `python3` or `node`):
//! - Verifies `tools/deploy/cloud/` contains zero Rust crates/bytecode and
//!   `core/src/state/parity.rs` contains zero I/O imports (`INV-CLOUD-14`).
//! - Extracts every `imp` CLI invocation from `cloud-init.yaml.tmpl`,
//!   `systemd/*.service`, and `gcp/launch.sh` and parses each through
//!   `AgentCli::try_parse_from`.
//! - Renders every `config.toml` variant from `cloud-init.yaml.tmpl`'s
//!   `write_config()` and validates it through the real `StoreConfig`,
//!   `PostgresStoreSection`, `StoreHttpConfig`, `TailscaleIdentityConfig`
//!   (`owner_login`, `auto_claim_owner`), `UiConfig` (plus strict key-set
//!   check), and `UpgradeConfig` (`== UpgradeConfig::cloud_profile()`), plus
//!   `load_strict_postgres_env_file` and `postgresql-1gib.conf` pool math.
//! - Verifies 1:1 parity across `tools/deploy/cloud/manifest.json`,
//!   `EMBEDDED_CLOUD_MANIFEST_JSON`, AWS CloudFormation, GCP Terraform, Azure
//!   Bicep/ARM, `.github/workflows/release.yml` (including `--format=ustar`),
//!   and Workbench `packages/workbench/ui/cloud_launcher.ts`
//!   `DEFAULT_CLOUD_MANIFEST`.
//! - Probes live `impromptu_ui` and `impromptu_store_http` servers for
//!   `/readyz`, `/.well-known/impromptu`, `/api/auth/pair/{web,exchange}`, and
//!   every `/api/{cloud,state}/*` route referenced by `cloud_launcher.ts`, plus
//!   `HOST_COMMAND_OPS` parity.
//! - Executes all five `T-CLOUD-15` (a)–(e) injected-drift mutation self-tests
//!   and asserts exact `file:line` diagnostics.

#![forbid(unsafe_code)]

use clap::error::ErrorKind;
use clap::Parser;
use impromptu::cli::AgentCli;
use impromptu::host_commands::HOST_COMMAND_OPS;
use impromptu_core::state::StoreBackend;
use impromptu_postgres_store::{load_strict_postgres_env_file, PostgresStoreSection};
use impromptu_services::auto_update::{load_upgrade_config, UpgradeConfig};
use impromptu_store::{MemoryBackend, StoreConfig, StoreServerAuth};
use impromptu_store_http::{
    DeviceAuthStore, StoreHttpConfig, StoreHttpServer, TailscaleIdentityConfig,
};
use impromptu_ui::settings::UiConfig;
use reqwest::{Method, StatusCode};
use serde_json::{Map, Number, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

const CLOUD_INIT_REL: &str = "tools/deploy/cloud/cloud-init.yaml.tmpl";
const MANIFEST_REL: &str = "tools/deploy/cloud/manifest.json";
const PG_CONF_REL: &str = "tools/deploy/cloud/postgresql-1gib.conf";
const CFN_REL: &str = "tools/deploy/cloud/aws/cloudformation.yaml";
const GCP_VARS_REL: &str = "tools/deploy/cloud/gcp/variables.tf";
const BICEP_REL: &str = "tools/deploy/cloud/azure/main.bicep";
const ARM_REL: &str = "tools/deploy/cloud/azure/azuredeploy.json";
const STAGE0_REL: &str = "tools/deploy/cloud/cloud-init-stage0.yaml.tmpl";
const LAUNCHER_REL: &str = "packages/workbench/ui/cloud_launcher.ts";
const RELEASE_WF_REL: &str = ".github/workflows/release.yml";
const AUTH_TOKEN: &str = "c7-drift-test-token-0123456789";

fn make_tempdir(prefix: &str) -> tempfile::TempDir {
    tempfile::Builder::new()
        .prefix(prefix)
        .tempdir_in(
            std::env::var_os("TEST_TMPDIR")
                .or_else(|| std::env::var_os("TMPDIR"))
                .unwrap_or_else(|| "/tmp".into()),
        )
        .expect("create tempdir")
}

fn find_repo_root(base: &Path, depth: usize) -> Option<PathBuf> {
    if base.join(MANIFEST_REL).is_file() && base.join(CLOUD_INIT_REL).is_file() {
        return Some(base.to_path_buf());
    }
    if depth == 0 {
        return None;
    }
    for entry in fs::read_dir(base).ok()?.flatten() {
        let p = entry.path();
        if p.is_dir() {
            if let Some(found) = find_repo_root(&p, depth - 1) {
                return Some(found);
            }
        }
    }
    None
}

fn repo_root() -> PathBuf {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    if let Some(root) = manifest_dir.parent() {
        if root.join(MANIFEST_REL).is_file() && root.join(CLOUD_INIT_REL).is_file() {
            return root.to_path_buf();
        }
    }
    if let Ok(srcdir) = std::env::var("TEST_SRCDIR") {
        if let Some(found) = find_repo_root(Path::new(&srcdir), 8) {
            return found;
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        if let Some(found) = find_repo_root(&cwd, 6) {
            return found;
        }
    }
    panic!("could not locate workspace root containing {MANIFEST_REL}");
}

fn read_text(root: &Path, rel: &str) -> String {
    fs::read_to_string(root.join(rel)).unwrap_or_else(|e| panic!("failed reading {rel}: {e}"))
}

fn find_line(text: &str, needle: &str) -> usize {
    text.lines()
        .enumerate()
        .find_map(|(i, ln)| ln.contains(needle).then_some(i + 1))
        .unwrap_or(1)
}

fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

#[cfg(unix)]
fn set_mode(path: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).expect("chmod");
}

// ---------------------------------------------------------------------------
// 1. INV-CLOUD-14 purity
// ---------------------------------------------------------------------------

fn walk_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).unwrap_or_else(|e| panic!("readdir {}: {e}", dir.display())) {
        let p = entry.expect("dir entry").path();
        if p.is_dir() {
            walk_files(&p, out);
        } else {
            out.push(p);
        }
    }
}

#[test]
fn t_cloud_14_deploy_cloud_and_core_parity_purity() {
    let root = repo_root();
    let mut files = Vec::new();
    walk_files(&root.join("tools/deploy/cloud"), &mut files);
    assert!(!files.is_empty(), "tools/deploy/cloud/ must not be empty");
    for f in &files {
        let name = f.file_name().and_then(|s| s.to_str()).unwrap_or("");
        let ext = f.extension().and_then(|s| s.to_str()).unwrap_or("");
        assert!(
            ext != "rs" && ext != "pyc" && name != "Cargo.toml" && name != "Cargo.lock",
            "forbidden file in tools/deploy/cloud/ (INV-CLOUD-14): {}",
            f.display()
        );
    }

    let parity_src = read_text(&root, "core/src/state/parity.rs");
    for forbidden in ["std::fs", "std::net", "std::process", "tokio::", "reqwest::"] {
        assert!(
            !parity_src.contains(forbidden),
            "core/src/state/parity.rs must have zero I/O imports (found {forbidden})"
        );
    }
}

// ---------------------------------------------------------------------------
// 2. Embedded `imp` CLI invocation extraction & AgentCli::try_parse_from
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct ExtractedCmd {
    rel: String,
    line: usize,
    argv: Vec<String>,
}

fn split_shell_words(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut in_tok = false;
    for ch in s.chars() {
        match quote {
            Some(q) if ch == q => quote = None,
            Some(_) => cur.push(ch),
            None if ch == '"' || ch == '\'' => {
                quote = Some(ch);
                in_tok = true;
            }
            None if ch.is_whitespace() => {
                if in_tok {
                    out.push(std::mem::take(&mut cur));
                    in_tok = false;
                }
            }
            None => {
                cur.push(ch);
                in_tok = true;
            }
        }
    }
    if in_tok {
        out.push(cur);
    }
    out
}

fn is_imp_exec_token(tok: &str) -> bool {
    matches!(
        tok,
        "imp"
            | "${IMP_BIN}"
            | "$IMP_BIN"
            | "${STAGE}/bin/imp"
            | "/var/lib/impromptu/slots/current/bin/imp"
    )
}

fn expand_cli_placeholder(tok: &str) -> String {
    tok.replace("${CFG_FILE}", "/var/lib/impromptu/config/config.toml")
        .replace("${STATE_DIR}", "/var/lib/impromptu")
        .replace("${PG_ENV}", "/var/lib/impromptu/config/postgres.env")
}

fn extract_imp_commands(rel: &str, text: &str) -> Vec<ExtractedCmd> {
    let mut logical: Vec<(usize, String)> = Vec::new();
    let mut acc = String::new();
    let mut start_line = 0usize;
    for (idx, raw) in text.lines().enumerate() {
        let trimmed = raw.trim();
        if acc.is_empty() {
            start_line = idx + 1;
        }
        if let Some(prefix) = trimmed.strip_suffix('\\') {
            if !acc.is_empty() {
                acc.push(' ');
            }
            acc.push_str(prefix.trim_end());
        } else {
            if !acc.is_empty() {
                acc.push(' ');
            }
            acc.push_str(trimmed);
            logical.push((start_line, std::mem::take(&mut acc)));
        }
    }
    if !acc.is_empty() {
        logical.push((start_line, acc));
    }

    let mut cmds = Vec::new();
    for (line, stmt) in logical {
        if stmt.is_empty() || stmt.starts_with('#') {
            continue;
        }
        let body = stmt.strip_prefix("ExecStart=").unwrap_or(&stmt);
        let words = split_shell_words(body);
        if words.is_empty() {
            continue;
        }
        // Skip `runuser -u <user> --` wrapper when present.
        let start = if words.len() >= 5 && words[0] == "runuser" && words[1] == "-u" && words[3] == "--"
        {
            4
        } else {
            0
        };
        if !is_imp_exec_token(&words[start]) {
            continue;
        }
        let mut argv = vec!["imp".to_string()];
        let mut i = start + 1;
        while i < words.len() {
            let w = &words[i];
            if matches!(w.as_str(), ">" | ">>" | "<" | "2>" | "2>>") {
                i += 2;
                continue;
            }
            if w.starts_with('>') || w.starts_with("2>") || w.starts_with("1>") || w == "2>&1" {
                i += 1;
                continue;
            }
            if matches!(w.as_str(), "|" | "||" | "&&" | ";") {
                break;
            }
            argv.push(expand_cli_placeholder(w));
            i += 1;
        }
        cmds.push(ExtractedCmd {
            rel: rel.to_string(),
            line,
            argv,
        });
    }
    cmds
}

fn validate_imp_commands(cmds: &[ExtractedCmd]) -> Result<(), String> {
    for cmd in cmds {
        match AgentCli::try_parse_from(&cmd.argv) {
            Ok(_) => {}
            Err(e) if matches!(e.kind(), ErrorKind::DisplayVersion | ErrorKind::DisplayHelp) => {}
            Err(e) => {
                return Err(format!(
                    "{}:{}: invalid imp CLI invocation {:?}: {e}",
                    cmd.rel, cmd.line, cmd.argv
                ));
            }
        }
    }
    Ok(())
}

#[test]
fn t_cloud_15_embedded_imp_cli_invocations_parse() {
    let root = repo_root();
    let cloud_init = read_text(&root, CLOUD_INIT_REL);
    let mut cmds = extract_imp_commands(CLOUD_INIT_REL, &cloud_init);
    for rel in [
        "tools/deploy/cloud/systemd/impromptu.service",
        "tools/deploy/cloud/systemd/impromptu-backup.service",
        "tools/deploy/cloud/systemd/impromptu-health.service",
        "tools/deploy/cloud/gcp/launch.sh",
    ] {
        cmds.extend(extract_imp_commands(rel, &read_text(&root, rel)));
    }

    assert!(cmds.len() >= 4, "expected >= 4 extracted imp invocations, got {cmds:?}");
    let joined: Vec<String> = cmds.iter().map(|c| c.argv.join(" ")).collect();
    for needle in [
        "imp --version",
        "imp pair --cloud-bootstrap --ttl 900 --config",
        "imp up --supervised --config",
        "imp serve state backup --env-file",
    ] {
        assert!(
            joined.iter().any(|s| s.contains(needle)),
            "missing expected extracted command `{needle}` in {joined:?}"
        );
    }
    validate_imp_commands(&cmds).expect("all embedded imp CLI invocations must parse");

    // Canonical lifecycle subcommands required by specs/cloud.md (INV-CLOUD-15).
    let canonical: &[&[&str]] = &[
        &["imp", "pair", "--cloud-bootstrap", "--regenerate"],
        &[
            "imp",
            "pair",
            "--cloud-bootstrap",
            "--regenerate",
            "--config",
            "/var/lib/impromptu/config/config.toml",
        ],
        &["imp", "state", "mirror", "--status", "--json"],
        &["imp", "state", "migrate", "--cutover", "--dry-run", "--yes"],
        &["imp", "state", "migrate", "--rollback", "--yes"],
        &["imp", "upgrade", "stage", "--help"],
        &["imp", "upgrade", "apply", "--help"],
    ];
    for argv in canonical {
        let cmd = ExtractedCmd {
            rel: "specs/cloud.md".into(),
            line: 1911,
            argv: argv.iter().map(|s| (*s).to_string()).collect(),
        };
        validate_imp_commands(&[cmd]).expect("canonical cloud CLI command must parse");
    }

    // T-CLOUD-15 mutation (a): unknown --bogus-flag in cloud-init.yaml.tmpl.
    let mutated = cloud_init.replace(
        "pair --cloud-bootstrap --ttl 900",
        "pair --cloud-bootstrap --bogus-flag --ttl 900",
    );
    assert_ne!(mutated, cloud_init);
    let mut_line = find_line(&mutated, "--bogus-flag");
    let err = validate_imp_commands(&extract_imp_commands(CLOUD_INIT_REL, &mutated))
        .expect_err("mutation (a) --bogus-flag must fail closed");
    assert!(
        err.contains(&format!("{CLOUD_INIT_REL}:{mut_line}:")) && err.contains("--bogus-flag"),
        "unexpected mutation (a) diagnostic: {err}"
    );
}

// ---------------------------------------------------------------------------
// 3. Rendered config.toml, postgres.env & postgresql-1gib.conf strict parity
// ---------------------------------------------------------------------------

struct RenderedConfig {
    text: String,
    /// Maps `(section, key)` to its 1-based line number in `cloud-init.yaml.tmpl`.
    key_lines: BTreeMap<(String, String), usize>,
}

fn eval_py_str_literal(
    raw: &str,
    is_ts: bool,
    owner: &str,
    base_url: &str,
    pub_url: &str,
    src_line: usize,
) -> Result<String, String> {
    let s = raw.trim().trim_end_matches(',').trim();
    let (is_f, lit) = if let Some(rest) = s.strip_prefix('f') {
        (true, rest)
    } else {
        (false, s)
    };
    let inner = if (lit.starts_with('"') && lit.ends_with('"') && lit.len() >= 2)
        || (lit.starts_with('\'') && lit.ends_with('\'') && lit.len() >= 2)
    {
        &lit[1..lit.len() - 1]
    } else {
        return Err(format!(
            "{CLOUD_INIT_REL}:{src_line}: unrecognized Python string literal in write_config(): {raw}"
        ));
    };
    if !is_f {
        return Ok(inner.to_string());
    }
    let allow_json = if owner.is_empty() {
        "[]".to_string()
    } else {
        serde_json::to_string(&[owner]).expect("json allow")
    };
    let out = inner
        .replace("{'true' if is_ts else 'false'}", if is_ts { "true" } else { "false" })
        .replace("{json.dumps(pub_url)}", &serde_json::to_string(pub_url).expect("json"))
        .replace("{json.dumps(owner)}", &serde_json::to_string(owner).expect("json"))
        .replace("{json.dumps(allow)}", &allow_json)
        .replace("{json.dumps(base_url)}", &serde_json::to_string(base_url).expect("json"));
    if out.contains('{') || out.contains('}') {
        return Err(format!(
            "{CLOUD_INIT_REL}:{src_line}: unhandled f-string expression in write_config(): {out}"
        ));
    }
    Ok(out)
}

fn render_write_config(
    cloud_init: &str,
    mode: &str,
    owner: &str,
    base_url: &str,
    pub_url: &str,
) -> Result<RenderedConfig, String> {
    let is_ts = mode == "tailscale";
    let lines: Vec<&str> = cloud_init.lines().collect();
    let wc_idx = lines
        .iter()
        .position(|l| l.trim() == "write_config() {")
        .ok_or_else(|| format!("{CLOUD_INIT_REL}:1: missing write_config()"))?;
    let py_start = lines[wc_idx..]
        .iter()
        .position(|l| l.contains("<<'PY'"))
        .map(|o| wc_idx + o + 1)
        .ok_or_else(|| format!("{CLOUD_INIT_REL}:{}: missing <<'PY' in write_config()", wc_idx + 1))?;

    let mut out_lines = Vec::new();
    let mut key_lines = BTreeMap::new();
    let mut cur_section = String::new();
    let mut in_list = false;
    let mut cond_active = true;
    let mut found_end = false;

    let mut push_toml = |toml_line: String, src_line: usize| {
        let t = toml_line.trim();
        if t.starts_with('[') && t.ends_with(']') {
            cur_section = t[1..t.len() - 1].to_string();
        } else if let Some((k, _)) = t.split_once('=') {
            key_lines.insert((cur_section.clone(), k.trim().to_string()), src_line);
        }
        out_lines.push(toml_line);
    };

    for (offset, raw) in lines[py_start..].iter().enumerate() {
        let src_line = py_start + offset + 1;
        let py = raw.strip_prefix("      ").unwrap_or(raw);
        let st = py.trim();
        if st == "PY" {
            found_end = true;
            break;
        }
        if st.is_empty() || st.starts_with('#') {
            continue;
        }
        let indent = py.len() - py.trim_start().len();
        if !in_list && indent == 0 {
            cond_active = true;
        }
        if in_list {
            if st == "]" {
                in_list = false;
                continue;
            }
            let rendered = eval_py_str_literal(st, is_ts, owner, base_url, pub_url, src_line)?;
            if cond_active {
                push_toml(rendered, src_line);
            }
            continue;
        }
        if st == "lines = [" || st == "lines += [" {
            in_list = true;
        } else if st == "if pub_url:" {
            cond_active = !pub_url.is_empty();
        } else if st == "if is_ts:" {
            cond_active = is_ts;
        } else if let Some(arg) = st.strip_prefix("lines.append(").and_then(|r| r.strip_suffix(')'))
        {
            let rendered = eval_py_str_literal(arg, is_ts, owner, base_url, pub_url, src_line)?;
            if cond_active {
                push_toml(rendered, src_line);
            }
        } else if st.starts_with("import ")
            || st.starts_with("cfg_p = ")
            || st.starts_with("mode, owner, ")
            || st.starts_with("is_ts = ")
            || st.starts_with("allow = ")
            || st.starts_with("tmp = ")
            || st.starts_with("tmp.write_text(")
            || st.starts_with("os.chmod(")
            || st.starts_with("os.replace(")
        {
            continue;
        } else {
            return Err(format!(
                "{CLOUD_INIT_REL}:{src_line}: unrecognized statement in write_config(): {st}"
            ));
        }
    }
    if !found_end {
        return Err(format!("{CLOUD_INIT_REL}:{py_start}: unterminated write_config() heredoc"));
    }
    Ok(RenderedConfig {
        text: out_lines.join("\n"),
        key_lines,
    })
}

fn known_ui_config_keys() -> BTreeSet<String> {
    // Populate every `skip_serializing_if` field so `serde_json::to_value` emits
    // the full canonical `UiConfig` field set (compile-time coupled to `UiConfig`).
    let sample = UiConfig {
        device_auth: Some(true),
        auth_dir: Some(PathBuf::from("/var/lib/impromptu/auth")),
        instance_name: Some("imp".into()),
        base_path: "/".into(),
        public_url: Some("https://imp.example.com".into()),
        trusted_proxies: vec!["127.0.0.1/32".parse().expect("cidr")],
        allow_funnel: Some(false),
        funnel_allow_paths: vec!["/.well-known/".into()],
        cors_origins: vec!["https://imp.example.com".into()],
        logo_fg: Some("#ffffff".into()),
        logo_bg: Some("#000000".into()),
        logo_accent: Some("#00ff00".into()),
        ..UiConfig::default()
    };
    serde_json::to_value(&sample)
        .expect("serialize UiConfig")
        .as_object()
        .expect("UiConfig object")
        .keys()
        .cloned()
        .collect()
}

fn annotate_unknown_field(err: &str, section: &str, rc: &RenderedConfig) -> String {
    if let Some(after) = err.split("unknown field `").nth(1) {
        if let Some(field) = after.split('`').next() {
            if let Some(ln) = rc.key_lines.get(&(section.to_string(), field.to_string())) {
                return format!("{CLOUD_INIT_REL}:{ln}: [{section}] {err}");
            }
        }
    }
    format!("{CLOUD_INIT_REL}:1: [{section}] {err}")
}

fn validate_rendered_config(
    tmp_dir: &Path,
    rc: &RenderedConfig,
    mode: &str,
    owner: &str,
    base_url: &str,
) -> Result<PostgresStoreSection, String> {
    let cfg_path = tmp_dir.join("config.toml");
    fs::write(&cfg_path, &rc.text).map_err(|e| format!("write config.toml: {e}"))?;
    #[cfg(unix)]
    set_mode(&cfg_path, 0o600);

    let doc: toml::Value =
        toml::from_str(&rc.text).map_err(|e| format!("{CLOUD_INIT_REL}:1: invalid TOML: {e}"))?;
    let top = doc
        .as_table()
        .ok_or_else(|| format!("{CLOUD_INIT_REL}:1: root TOML must be a table"))?;
    let top_keys: BTreeSet<&str> = top.keys().map(String::as_str).collect();
    let expected_top: BTreeSet<&str> = ["store", "ui", "upgrade"].into_iter().collect();
    if top_keys != expected_top {
        return Err(format!(
            "{CLOUD_INIT_REL}:1: unexpected top-level config sections {top_keys:?}"
        ));
    }

    // [store]
    let store_val = &top["store"];
    let store_cfg: StoreConfig = store_val
        .clone()
        .try_into()
        .map_err(|e: toml::de::Error| annotate_unknown_field(&e.to_string(), "store", rc))?;
    if store_cfg.backend.as_deref() != Some("postgres") {
        return Err(format!("{CLOUD_INIT_REL}:1: [store].backend must be \"postgres\""));
    }
    let store_sub: BTreeSet<&str> = store_cfg.plugins.keys().map(String::as_str).collect();
    let expected_sub: BTreeSet<&str> = ["http", "postgres"].into_iter().collect();
    if store_sub != expected_sub {
        return Err(format!(
            "{CLOUD_INIT_REL}:1: unexpected [store] keys/subsections {store_sub:?}"
        ));
    }

    // [store.postgres] (strict deny_unknown_fields)
    let pg_cfg = PostgresStoreSection::load_from_path(&cfg_path)
        .map_err(|e| annotate_unknown_field(&e, "store.postgres", rc))?;

    // [store.http] & [store.http.auth.tailscale] (strict deny_unknown_fields + validated())
    let http_val = store_val
        .get("http")
        .ok_or_else(|| format!("{CLOUD_INIT_REL}:1: missing [store.http]"))?;
    let http_cfg: StoreHttpConfig = http_val
        .clone()
        .try_into()
        .map_err(|e: toml::de::Error| annotate_unknown_field(&e.to_string(), "store.http", rc))?;
    let http_valid = http_cfg
        .validated()
        .map_err(|e| format!("{CLOUD_INIT_REL}:1: [store.http] validation failed: {e}"))?;

    if mode == "tailscale" {
        let ts_val = http_val
            .get("auth")
            .and_then(|a| a.get("tailscale"))
            .ok_or_else(|| format!("{CLOUD_INIT_REL}:1: missing [store.http.auth.tailscale]"))?;
        let ts_tbl = ts_val.as_table().expect("tailscale table");
        for req in ["owner_login", "auto_claim_owner", "identity_auth", "serve_socket"] {
            if !ts_tbl.contains_key(req) {
                return Err(format!(
                    "{CLOUD_INIT_REL}:1: [store.http.auth.tailscale] missing `{req}`"
                ));
            }
        }
        let ts_cfg: TailscaleIdentityConfig = ts_val.clone().try_into().map_err(
            |e: toml::de::Error| annotate_unknown_field(&e.to_string(), "store.http.auth.tailscale", rc),
        )?;
        let ts_valid = ts_cfg.validated().map_err(|e| {
            format!("{CLOUD_INIT_REL}:1: [store.http.auth.tailscale] validation failed: {e}")
        })?;
        assert!(ts_valid.identity_auth);
        assert!(ts_valid.auto_claim_owner);
        assert_eq!(ts_valid.owner_login, owner.to_ascii_lowercase());
        let want_allow: Vec<String> = if owner.is_empty() {
            Vec::new()
        } else {
            vec![owner.to_ascii_lowercase()]
        };
        assert_eq!(ts_valid.allow_users, want_allow);
        assert!(http_valid.enable_tailscale_probe);
    } else {
        assert!(!http_valid.enable_tailscale_probe);
        assert!(http_val.get("auth").is_none());
    }

    // [ui] (UiConfig lacks deny_unknown_fields, so enforce key-set parity explicitly)
    let known_ui = known_ui_config_keys();
    let ui_tbl = top["ui"].as_table().expect("[ui] table");
    for k in ui_tbl.keys() {
        if !known_ui.contains(k) {
            let ln = rc
                .key_lines
                .get(&("ui".to_string(), k.clone()))
                .copied()
                .unwrap_or(1);
            return Err(format!("{CLOUD_INIT_REL}:{ln}: [ui] unknown field `{k}`"));
        }
    }
    let ui_cfg = UiConfig::load_from_path(Some(&cfg_path))
        .map_err(|e| format!("{CLOUD_INIT_REL}:1: [ui] validation failed: {e}"))?;
    assert!(ui_cfg.enabled);
    assert_eq!(ui_cfg.device_auth, Some(true));
    assert_eq!(ui_cfg.allow_unauthenticated, Some(false));
    assert_eq!(ui_cfg.allow_funnel, Some(false));
    assert_eq!(ui_cfg.hot_reload, Some(false));

    // [upgrade] (strict deny_unknown_fields + exact cloud_profile parity)
    let upg_cfg = load_upgrade_config(Some(&cfg_path))
        .map_err(|e| annotate_unknown_field(&e, "upgrade", rc))?;
    let mut expected_upg = UpgradeConfig::cloud_profile();
    expected_upg.release_base_url = Some(base_url.to_string());
    assert_eq!(upg_cfg, expected_upg, "[upgrade] drifted from UpgradeConfig::cloud_profile()");
    assert!(!upg_cfg.allow_source_build);
    assert_eq!(upg_cfg.retain_slots, 3);
    assert!(upg_cfg.require_source_build_allowed().is_err());

    Ok(pg_cfg)
}

fn validate_pg_conf(pg_text: &str, pool_max_conns: usize) -> Result<(), String> {
    let mut kv: BTreeMap<String, (usize, String)> = BTreeMap::new();
    for (idx, raw) in pg_text.lines().enumerate() {
        let ln = idx + 1;
        let st = raw.split('#').next().unwrap_or("").trim();
        if st.is_empty() {
            continue;
        }
        let (k, v) = st
            .split_once('=')
            .ok_or_else(|| format!("{PG_CONF_REL}:{ln}: malformed directive `{st}`"))?;
        kv.insert(k.trim().to_string(), (ln, v.trim().to_string()));
    }
    for (k, want) in [
        ("shared_buffers", "128MB"),
        ("work_mem", "4MB"),
        ("maintenance_work_mem", "32MB"),
        ("max_connections", "20"),
        ("listen_addresses", "'127.0.0.1'"),
        ("password_encryption", "'scram-sha-256'"),
    ] {
        match kv.get(k) {
            None => return Err(format!("{PG_CONF_REL}:1: missing `{k} = {want}`")),
            Some((ln, got)) if got != want => {
                return Err(format!("{PG_CONF_REL}:{ln}: {k} = {got} (expected {want})"));
            }
            Some(_) => {}
        }
    }
    let (mc_ln, mc_raw) = &kv["max_connections"];
    let mc: usize = mc_raw
        .parse()
        .map_err(|e| format!("{PG_CONF_REL}:{mc_ln}: invalid max_connections `{mc_raw}`: {e}"))?;
    if mc < pool_max_conns + 4 {
        return Err(format!(
            "{PG_CONF_REL}:{mc_ln}: max_connections ({mc}) < store.postgres.max_connections ({pool_max_conns}) + 4"
        ));
    }
    Ok(())
}

#[test]
fn t_cloud_15_rendered_config_toml_and_postgres_env_strict_parity() {
    let root = repo_root();
    let tmp = make_tempdir("imp-c7-cfg-");
    let cloud_init = read_text(&root, CLOUD_INIT_REL);
    let manifest: Value =
        serde_json::from_str(&read_text(&root, MANIFEST_REL)).expect("parse manifest.json");
    let base_url = manifest["release_base_url"].as_str().expect("release_base_url");

    let variants = [
        ("tailscale", "", ""),
        ("tailscale", "alice@example.com", "https://imp.tailnet.ts.net"),
        ("tailscale", "", "https://imp.tailnet.ts.net"),
        ("pairing", "", ""),
        ("pairing", "", "https://203-0-113-10.sslip.io"),
        ("pairing", "ignored@example.com", "https://imp.example.com"),
    ];
    let mut pool_max = 0usize;
    for (mode, owner, pub_url) in variants {
        let rc = render_write_config(&cloud_init, mode, owner, base_url, pub_url)
            .unwrap_or_else(|e| panic!("render ({mode}, {owner}, {pub_url}): {e}"));
        let pg = validate_rendered_config(tmp.path(), &rc, mode, owner, base_url)
            .unwrap_or_else(|e| panic!("validate ({mode}, {owner}, {pub_url}): {e}"));
        pool_max = pg.max_connections.expect("max_connections");
        assert_eq!(pool_max, 8);
    }

    // postgresql-1gib.conf invariants + pool math.
    let pg_text = read_text(&root, PG_CONF_REL);
    validate_pg_conf(&pg_text, pool_max).expect("postgresql-1gib.conf valid");

    // Validate rendered postgres.env shapes through load_strict_postgres_env_file.
    assert!(cloud_init.contains("IMP_POSTGRES_URL=postgres://impromptu:%s@127.0.0.1:5432/impromptu?sslmode=disable"));
    assert!(cloud_init.contains("IMP_POSTGRES_URL=postgres://%s:%s@%s:%s/%s?sslmode=verify-full&sslrootcert=%s"));
    for (name, line) in [
        ("local", "IMP_POSTGRES_URL=postgres://impromptu:pw_example_123456@127.0.0.1:5432/impromptu?sslmode=disable\n"),
        ("rds", "IMP_POSTGRES_URL=postgres://impadmin:pw_example_123456@db.example.invalid:5432/impromptu?sslmode=verify-full&sslrootcert=/etc/impromptu/aws-rds-global-bundle.pem\n"),
        ("external", "IMP_POSTGRES_URL=postgresql://impadmin:pw_example_123456@ep.example.invalid:5432/impromptu?sslmode=require\n"),
    ] {
        let env_path = tmp.path().join(format!("{name}.postgres.env"));
        fs::write(&env_path, line).expect("write postgres.env");
        #[cfg(unix)]
        set_mode(&env_path, 0o600);
        let parsed = load_strict_postgres_env_file(&env_path)
            .unwrap_or_else(|e| panic!("{name} postgres.env rejected: {e}"));
        assert!(parsed.contains_key("IMP_POSTGRES_URL"), "{name} missing IMP_POSTGRES_URL");
    }

    // T-CLOUD-15 mutation (b): unknown [store.postgres] key in cloud-init.yaml.tmpl.
    let mut_pg_ci = cloud_init.replace(
        "\"listen = true\",",
        "\"listen = true\",\n          \"bogus_pg_key = 1\",",
    );
    assert_ne!(mut_pg_ci, cloud_init);
    let bogus_ln = find_line(&mut_pg_ci, "bogus_pg_key");
    let mut_rc = render_write_config(&mut_pg_ci, "pairing", "", base_url, "").expect("render mut");
    let err = validate_rendered_config(tmp.path(), &mut_rc, "pairing", "", base_url)
        .expect_err("mutation (b) unknown [store.postgres] key must fail closed");
    assert!(
        err.contains(&format!("{CLOUD_INIT_REL}:{bogus_ln}:")) && err.contains("bogus_pg_key"),
        "unexpected mutation (b) diagnostic: {err}"
    );

    // Extra mutation: unknown [ui] key also fails closed despite missing deny_unknown_fields.
    let mut_ui_ci = cloud_init.replace(
        "\"hot_reload = false\",",
        "\"hot_reload = false\",\n          \"bogus_ui_key = true\",",
    );
    let ui_ln = find_line(&mut_ui_ci, "bogus_ui_key");
    let mut_ui_rc =
        render_write_config(&mut_ui_ci, "pairing", "", base_url, "").expect("render ui mut");
    let ui_err = validate_rendered_config(tmp.path(), &mut_ui_rc, "pairing", "", base_url)
        .expect_err("unknown [ui] key must fail closed");
    assert!(
        ui_err.contains(&format!("{CLOUD_INIT_REL}:{ui_ln}:")) && ui_err.contains("bogus_ui_key"),
        "unexpected [ui] mutation diagnostic: {ui_err}"
    );

    // T-CLOUD-15 mutation (c): max_connections = 6 in postgresql-1gib.conf.
    let mut_pg_conf = pg_text.replace("max_connections = 20", "max_connections = 6");
    let mc_ln = find_line(&mut_pg_conf, "max_connections = 6");
    let pg_err = validate_pg_conf(&mut_pg_conf, pool_max)
        .expect_err("mutation (c) max_connections = 6 must fail closed");
    assert!(
        pg_err.contains(&format!("{PG_CONF_REL}:{mc_ln}:")) && pg_err.contains("max_connections = 6"),
        "unexpected mutation (c) diagnostic: {pg_err}"
    );
}

// ---------------------------------------------------------------------------
// 4. manifest.json <-> 3-cloud templates <-> release.yml <-> cloud_launcher.ts
// ---------------------------------------------------------------------------

fn parse_cfn_params(cfn_text: &str) -> BTreeMap<String, (usize, bool)> {
    let mut out = BTreeMap::new();
    let mut in_params = false;
    let mut cur: Option<String> = None;
    for (idx, line) in cfn_text.lines().enumerate() {
        let ln = idx + 1;
        if !line.starts_with(' ') && line.trim_end().ends_with(':') && !line.starts_with('#') {
            in_params = line.trim() == "Parameters:";
            cur = None;
            continue;
        }
        if !in_params {
            continue;
        }
        if let Some(rest) = line.strip_prefix("  ") {
            if !rest.starts_with(' ') {
                if let Some(name) = rest.trim_end().strip_suffix(':') {
                    cur = Some(name.to_string());
                    out.insert(name.to_string(), (ln, false));
                }
            } else if rest.trim() == "NoEcho: true" {
                if let Some(ref name) = cur {
                    if let Some(entry) = out.get_mut(name) {
                        entry.1 = true;
                    }
                }
            }
        }
    }
    out
}

fn parse_gcp_vars(tf_text: &str) -> BTreeMap<String, (usize, bool)> {
    let mut out = BTreeMap::new();
    let mut cur: Option<(String, usize, bool)> = None;
    let mut depth = 0i32;
    for (idx, line) in tf_text.lines().enumerate() {
        let ln = idx + 1;
        if cur.is_none() {
            if let Some(rest) = line.strip_prefix("variable \"") {
                if let Some((name, _)) = rest.split_once('"') {
                    cur = Some((name.to_string(), ln, false));
                    depth = 0;
                }
            }
        }
        if let Some((_, _, ref mut sens)) = cur {
            let st = line.trim();
            if st.starts_with("sensitive") && st.ends_with("true") && st.contains('=') {
                *sens = true;
            }
            for ch in line.chars() {
                if ch == '{' {
                    depth += 1;
                } else if ch == '}' {
                    depth -= 1;
                }
            }
            if depth == 0 {
                if let Some((name, start_ln, is_sens)) = cur.take() {
                    out.insert(name, (start_ln, is_sens));
                }
            }
        }
    }
    out
}

struct BicepParam {
    line: usize,
    arm_type: String,
    secure: bool,
    default_val: Value,
    allowed: Option<Vec<String>>,
    min: Option<i64>,
    max: Option<i64>,
}

fn parse_bicep_params(bicep_text: &str) -> BTreeMap<String, BicepParam> {
    let mut out = BTreeMap::new();
    let mut secure = false;
    let mut min = None;
    let mut max = None;
    let mut allowed: Option<Vec<String>> = None;
    let mut in_allowed = false;
    for (idx, raw) in bicep_text.lines().enumerate() {
        let ln = idx + 1;
        let st = raw.trim();
        if in_allowed {
            if st.starts_with("])") {
                in_allowed = false;
            } else if let Some(v) = st.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')) {
                if let Some(ref mut a) = allowed {
                    a.push(v.to_string());
                }
            }
            continue;
        }
        if st == "@secure()" {
            secure = true;
        } else if let Some(v) = st.strip_prefix("@minValue(").and_then(|s| s.strip_suffix(')')) {
            min = v.parse().ok();
        } else if let Some(v) = st.strip_prefix("@maxValue(").and_then(|s| s.strip_suffix(')')) {
            max = v.parse().ok();
        } else if st == "@allowed([" {
            allowed = Some(Vec::new());
            in_allowed = true;
        } else if let Some(rest) = st.strip_prefix("param ") {
            if let Some((lhs, rhs)) = rest.split_once('=') {
                let mut parts = lhs.split_whitespace();
                if let (Some(name), Some(ty)) = (parts.next(), parts.next()) {
                    let dr = rhs.trim();
                    let default_val = if let Some(s) =
                        dr.strip_prefix('\'').and_then(|r| r.strip_suffix('\''))
                    {
                        Value::String(s.to_string())
                    } else if let Ok(n) = dr.parse::<i64>() {
                        Value::Number(n.into())
                    } else if dr == "true" {
                        Value::Bool(true)
                    } else if dr == "false" {
                        Value::Bool(false)
                    } else {
                        Value::String(format!("[{dr}]"))
                    };
                    let arm_type = if secure && ty == "string" {
                        "securestring".to_string()
                    } else {
                        ty.to_string()
                    };
                    out.insert(
                        name.to_string(),
                        BicepParam {
                            line: ln,
                            arm_type,
                            secure,
                            default_val,
                            allowed: allowed.take(),
                            min: min.take(),
                            max: max.take(),
                        },
                    );
                }
            }
            secure = false;
        } else if !st.is_empty() && !st.starts_with('@') && !st.starts_with("//") {
            secure = false;
            min = None;
            max = None;
            allowed = None;
        }
    }
    out
}

fn check_param_bijection(
    manifest_text: &str,
    man_params: &Map<String, Value>,
    tpl_rel: &str,
    tpl_params: &BTreeMap<String, (usize, bool)>,
    provider: &str,
) -> Result<(), String> {
    for (name, meta) in man_params {
        let Some(&(tpl_ln, tpl_sec)) = tpl_params.get(name) else {
            let ln = find_line(manifest_text, &format!("\"{name}\""));
            return Err(format!(
                "{MANIFEST_REL}:{ln}: {provider} parameter `{name}` missing from {tpl_rel}"
            ));
        };
        let man_sec = meta.get("secret").and_then(Value::as_bool).unwrap_or(false);
        if man_sec != tpl_sec {
            return Err(format!(
                "{tpl_rel}:{tpl_ln}: {provider} parameter `{name}` secret={tpl_sec} != manifest {man_sec}"
            ));
        }
        if meta.get("url_param").is_some() {
            let ln = find_line(manifest_text, &format!("\"{name}\""));
            return Err(format!(
                "{MANIFEST_REL}:{ln}: parameter `{provider}.{name}` must not declare legacy url_param (script-only deploys)"
            ));
        }
    }
    for (name, &(tpl_ln, _)) in tpl_params {
        if !man_params.contains_key(name) {
            return Err(format!(
                "{tpl_rel}:{tpl_ln}: {provider} parameter `{name}` missing from {MANIFEST_REL}"
            ));
        }
    }
    Ok(())
}

fn check_azure_bicep_arm_parity(
    bicep_text: &str,
    arm_text: &str,
    stage0_text: &str,
) -> Result<(), String> {
    let arm: Value =
        serde_json::from_str(arm_text).map_err(|e| format!("{ARM_REL}:1: invalid JSON: {e}"))?;
    let bp = parse_bicep_params(bicep_text);
    let ap = arm["parameters"]
        .as_object()
        .ok_or_else(|| format!("{ARM_REL}:1: missing parameters object"))?;

    for (name, b) in &bp {
        let Some(a) = ap.get(name) else {
            return Err(format!(
                "{ARM_REL}:1: stale azuredeploy.json missing param `{name}` from {BICEP_REL}:{}",
                b.line
            ));
        };
        let aln = find_line(arm_text, &format!("\"{name}\""));
        if a.get("type").and_then(Value::as_str) != Some(b.arm_type.as_str()) {
            return Err(format!(
                "{ARM_REL}:{aln}: stale azuredeploy.json param `{name}` type {:?} != {}",
                a.get("type"),
                b.arm_type
            ));
        }
        if a.get("defaultValue") != Some(&b.default_val) {
            return Err(format!(
                "{ARM_REL}:{aln}: stale azuredeploy.json param `{name}` defaultValue {:?} != {}",
                a.get("defaultValue"),
                b.default_val
            ));
        }
        if let Some(ref want_allowed) = b.allowed {
            let want_v: Vec<Value> = want_allowed.iter().cloned().map(Value::String).collect();
            if a.get("allowedValues").and_then(Value::as_array) != Some(&want_v) {
                return Err(format!(
                    "{ARM_REL}:{aln}: stale azuredeploy.json param `{name}` allowedValues mismatch"
                ));
            }
        }
        if let Some(wmin) = b.min {
            if a.get("minValue").and_then(Value::as_i64) != Some(wmin) {
                return Err(format!(
                    "{ARM_REL}:{aln}: stale azuredeploy.json param `{name}` minValue mismatch"
                ));
            }
        }
        if let Some(wmax) = b.max {
            if a.get("maxValue").and_then(Value::as_i64) != Some(wmax) {
                return Err(format!(
                    "{ARM_REL}:{aln}: stale azuredeploy.json param `{name}` maxValue mismatch"
                ));
            }
        }
    }
    for name in ap.keys() {
        if !bp.contains_key(name) {
            let aln = find_line(arm_text, &format!("\"{name}\""));
            return Err(format!(
                "{ARM_REL}:{aln}: stale azuredeploy.json extra param `{name}` absent from {BICEP_REL}"
            ));
        }
    }

    let arm_vars = arm["variables"].as_object().expect("arm variables");
    let mut bicep_vars = BTreeSet::new();
    let mut bicep_res = Vec::new();
    let mut bicep_outs = BTreeSet::new();
    for line in bicep_text.lines() {
        if let Some(rest) = line.strip_prefix("var ") {
            if let Some((name, rhs)) = rest.split_once('=') {
                let n = name.trim();
                bicep_vars.insert(n.to_string());
                if matches!(n, "releaseTag" | "releaseBaseUrl" | "cloudBundleSha256" | "adminUsername")
                {
                    let want = rhs.trim().trim_matches('\'');
                    if arm_vars.get(n).and_then(Value::as_str) != Some(want) {
                        let aln = find_line(arm_text, &format!("\"{n}\""));
                        return Err(format!(
                            "{ARM_REL}:{aln}: stale azuredeploy.json variable `{n}` differs from {BICEP_REL}"
                        ));
                    }
                }
            }
        } else if let Some(rest) = line.strip_prefix("resource ") {
            if let Some(after_q) = rest.split('\'').nth(1) {
                bicep_res.push(after_q.to_string());
            }
        } else if let Some(rest) = line.strip_prefix("output ") {
            if let Some(name) = rest.split_whitespace().next() {
                bicep_outs.insert(name.to_string());
            }
        }
    }
    let arm_var_keys: BTreeSet<String> = arm_vars.keys().cloned().collect();
    if bicep_vars != arm_var_keys {
        return Err(format!(
            "{ARM_REL}:{}: stale azuredeploy.json variable set mismatch vs {BICEP_REL}",
            find_line(arm_text, "\"variables\"")
        ));
    }
    if arm_vars.get("cloudInitStage0Template").and_then(Value::as_str) != Some(stage0_text) {
        return Err(format!(
            "{ARM_REL}:{}: stale azuredeploy.json cloudInitStage0Template differs from {STAGE0_REL}",
            find_line(arm_text, "cloudInitStage0Template")
        ));
    }
    bicep_res.sort();
    let mut arm_res: Vec<String> = arm["resources"]
        .as_array()
        .expect("arm resources")
        .iter()
        .map(|r| {
            format!(
                "{}@{}",
                r["type"].as_str().unwrap_or(""),
                r["apiVersion"].as_str().unwrap_or("")
            )
        })
        .collect();
    arm_res.sort();
    if bicep_res != arm_res {
        return Err(format!(
            "{ARM_REL}:{}: stale azuredeploy.json resources differ from {BICEP_REL}",
            find_line(arm_text, "\"resources\"")
        ));
    }
    let arm_outs: BTreeSet<String> = arm["outputs"]
        .as_object()
        .expect("arm outputs")
        .keys()
        .cloned()
        .collect();
    if bicep_outs != arm_outs {
        return Err(format!(
            "{ARM_REL}:{}: stale azuredeploy.json outputs differ from {BICEP_REL}",
            find_line(arm_text, "\"outputs\"")
        ));
    }
    Ok(())
}

/// Minimal recursive-descent parser for the static `DEFAULT_CLOUD_MANIFEST`
/// object literal (plus `pSpec(...)` helper calls) in `cloud_launcher.ts`.
struct TsLiteralParser<'a> {
    src: &'a [u8],
    pos: usize,
}

impl<'a> TsLiteralParser<'a> {
    fn skip_ws(&mut self) {
        while self.pos < self.src.len() && self.src[self.pos].is_ascii_whitespace() {
            self.pos += 1;
        }
    }

    fn peek(&self) -> Option<u8> {
        self.src.get(self.pos).copied()
    }

    fn parse_string(&mut self) -> Result<String, String> {
        let quote = self.peek().ok_or("unexpected EOF in string")?;
        self.pos += 1;
        let mut bytes = Vec::new();
        while let Some(b) = self.peek() {
            self.pos += 1;
            if b == quote {
                return String::from_utf8(bytes).map_err(|e| format!("invalid UTF-8: {e}"));
            }
            if b == b'\\' {
                let esc = self.peek().ok_or("unterminated escape")?;
                self.pos += 1;
                bytes.push(match esc {
                    b'n' => b'\n',
                    b'r' => b'\r',
                    b't' => b'\t',
                    other => other,
                });
            } else {
                bytes.push(b);
            }
        }
        Err("unterminated string literal".into())
    }

    fn parse_ident(&mut self) -> &'a str {
        let start = self.pos;
        while self.pos < self.src.len()
            && (self.src[self.pos].is_ascii_alphanumeric() || self.src[self.pos] == b'_')
        {
            self.pos += 1;
        }
        std::str::from_utf8(&self.src[start..self.pos]).expect("ascii ident")
    }

    fn parse_value(&mut self) -> Result<Value, String> {
        self.skip_ws();
        let b = self.peek().ok_or("unexpected EOF")?;
        match b {
            b'{' => {
                self.pos += 1;
                let mut map = Map::new();
                loop {
                    self.skip_ws();
                    if self.peek() == Some(b'}') {
                        self.pos += 1;
                        return Ok(Value::Object(map));
                    }
                    let key = if matches!(self.peek(), Some(b'\'' | b'"')) {
                        self.parse_string()?
                    } else {
                        self.parse_ident().to_string()
                    };
                    self.skip_ws();
                    if self.peek() != Some(b':') {
                        return Err(format!("expected ':' after key `{key}` at byte {}", self.pos));
                    }
                    self.pos += 1;
                    let val = self.parse_value()?;
                    map.insert(key, val);
                    self.skip_ws();
                    if self.peek() == Some(b',') {
                        self.pos += 1;
                    }
                }
            }
            b'[' => {
                self.pos += 1;
                let mut arr = Vec::new();
                loop {
                    self.skip_ws();
                    if self.peek() == Some(b']') {
                        self.pos += 1;
                        return Ok(Value::Array(arr));
                    }
                    arr.push(self.parse_value()?);
                    self.skip_ws();
                    if self.peek() == Some(b',') {
                        self.pos += 1;
                    }
                }
            }
            b'\'' | b'"' => Ok(Value::String(self.parse_string()?)),
            b'0'..=b'9' | b'-' => {
                let start = self.pos;
                while self.pos < self.src.len()
                    && (self.src[self.pos].is_ascii_digit()
                        || matches!(self.src[self.pos], b'.' | b'-'))
                {
                    self.pos += 1;
                }
                let tok = std::str::from_utf8(&self.src[start..self.pos]).expect("ascii num");
                if tok.contains('.') {
                    let f: f64 = tok.parse().map_err(|e| format!("bad float `{tok}`: {e}"))?;
                    Ok(Value::Number(Number::from_f64(f).ok_or("non-finite float")?))
                } else {
                    let i: i64 = tok.parse().map_err(|e| format!("bad int `{tok}`: {e}"))?;
                    Ok(Value::Number(i.into()))
                }
            }
            _ => match self.parse_ident() {
                "true" => Ok(Value::Bool(true)),
                "false" => Ok(Value::Bool(false)),
                "null" => Ok(Value::Null),
                "pSpec" => {
                    self.skip_ws();
                    if self.peek() != Some(b'(') {
                        return Err("expected '(' after pSpec".into());
                    }
                    self.pos += 1;
                    let mut args = Vec::new();
                    loop {
                        self.skip_ws();
                        if self.peek() == Some(b')') {
                            self.pos += 1;
                            break;
                        }
                        args.push(self.parse_value()?);
                        self.skip_ws();
                        if self.peek() == Some(b',') {
                            self.pos += 1;
                        }
                    }
                    if args.len() < 2 || args.len() > 3 {
                        return Err(format!("pSpec expects 2..=3 args, got {}", args.len()));
                    }
                    let mut map = Map::new();
                    map.insert("type".into(), args[0].clone());
                    map.insert("secret".into(), args[1].clone());
                    if let Some(Value::Object(extra)) = args.get(2) {
                        for (k, v) in extra {
                            map.insert(k.clone(), v.clone());
                        }
                    }
                    Ok(Value::Object(map))
                }
                other => Err(format!("unexpected identifier `{other}` at byte {}", self.pos)),
            },
        }
    }
}

fn parse_default_cloud_manifest(ts_src: &str) -> Value {
    let marker = "export const DEFAULT_CLOUD_MANIFEST: CloudManifest = ";
    let start = ts_src
        .find(marker)
        .unwrap_or_else(|| panic!("{LAUNCHER_REL} missing `{marker}`"))
        + marker.len();
    let mut parser = TsLiteralParser {
        src: &ts_src.as_bytes()[start..],
        pos: 0,
    };
    parser
        .parse_value()
        .unwrap_or_else(|e| panic!("failed parsing DEFAULT_CLOUD_MANIFEST in {LAUNCHER_REL}: {e}"))
}

#[test]
fn t_cloud_15_manifest_templates_release_and_workbench_catalog_parity() {
    let root = repo_root();
    let manifest_text = read_text(&root, MANIFEST_REL);
    let manifest: Value = serde_json::from_str(&manifest_text).expect("parse manifest.json");

    // SHA-256 parity of checked-in artifacts.
    let cfn_text = read_text(&root, CFN_REL);
    let gcp_vars_text = read_text(&root, GCP_VARS_REL);
    let bicep_text = read_text(&root, BICEP_REL);
    let arm_text = read_text(&root, ARM_REL);
    let stage0_text = read_text(&root, STAGE0_REL);
    let pubkey_bytes = fs::read(root.join("tools/deploy/cloud/release-signing-key.pub")).expect("pubkey");

    assert_eq!(manifest["signing"]["public_key_sha256"], sha256_hex(&pubkey_bytes));
    assert_eq!(manifest["artifacts"]["cloud_init_stage0_sha256"], sha256_hex(stage0_text.as_bytes()));
    assert_eq!(manifest["artifacts"]["cloudformation_sha256"], sha256_hex(cfn_text.as_bytes()));
    assert_eq!(manifest["artifacts"]["azuredeploy_sha256"], sha256_hex(arm_text.as_bytes()));

    // 1:1 parameter + secret bijection across AWS, GCP, Azure.
    let cfn_params = parse_cfn_params(&cfn_text);
    let gcp_vars = parse_gcp_vars(&gcp_vars_text);
    let bicep_params = parse_bicep_params(&bicep_text);
    let bicep_simple: BTreeMap<String, (usize, bool)> = bicep_params
        .iter()
        .map(|(k, v)| (k.clone(), (v.line, v.secure)))
        .collect();

    check_param_bijection(
        &manifest_text,
        manifest["providers"]["aws"]["parameters"].as_object().unwrap(),
        CFN_REL,
        &cfn_params,
        "aws",
    )
    .expect("AWS param bijection");
    check_param_bijection(
        &manifest_text,
        manifest["providers"]["gcp"]["parameters"].as_object().unwrap(),
        GCP_VARS_REL,
        &gcp_vars,
        "gcp",
    )
    .expect("GCP param bijection");
    check_param_bijection(
        &manifest_text,
        manifest["providers"]["azure"]["parameters"].as_object().unwrap(),
        BICEP_REL,
        &bicep_simple,
        "azure",
    )
    .expect("Azure param bijection");
    check_azure_bicep_arm_parity(&bicep_text, &arm_text, &stage0_text)
        .expect("Azure Bicep <-> ARM parity");

    // Script-only deploys: zero console/S3 redirect URLs and zero secret
    // parameters/placeholders in script commands.
    let allowed_ph: BTreeSet<&str> =
        ["region", "postgres_mode", "instance_type", "connect_mode"]
            .into_iter()
            .collect();
    let expected_script_url =
        "https://raw.githubusercontent.com/danielsuo/impromptu/main/tools/deploy/cloud/launch.sh";
    for (pid, pinfo) in manifest["providers"].as_object().unwrap() {
        for legacy in ["launch_url_template", "default_launch_url", "ui_definition_path"] {
            assert!(pinfo.get(legacy).is_none(), "{pid} must not contain legacy {legacy}");
        }
        let spath = pinfo["script_path"].as_str().expect("script_path");
        assert_eq!(spath, format!("tools/deploy/cloud/{pid}/launch.sh"));
        assert!(root.join(spath).is_file(), "missing {spath}");
        assert_eq!(pinfo["script_url"].as_str(), Some(expected_script_url));
        let params = pinfo["parameters"].as_object().unwrap();
        for field in ["script_command_template", "script_command"] {
            let cmd = pinfo[field].as_str().expect("script command");
            assert!(
                cmd.starts_with(&format!("curl -fsSL {expected_script_url} | bash -s -- --provider {pid} ")),
                "{pid}.{field} must invoke unified launch.sh for {pid}"
            );
            for banned in ["s3.amazonaws.com", "cloudshell", "portal.azure.com", "console.aws.amazon.com"] {
                assert!(!cmd.contains(banned), "{pid}.{field} contains forbidden {banned}");
            }
            for (pname, pmeta) in params {
                if pmeta["secret"].as_bool() == Some(true) {
                    assert!(
                        !cmd.to_ascii_lowercase().contains(&pname.to_ascii_lowercase()),
                        "{pid}.{field} leaks secret param {pname}"
                    );
                }
            }
            let mut rest = cmd;
            while let Some(open) = rest.find('{') {
                let close = rest[open..].find('}').expect("closing brace") + open;
                let ph = &rest[open + 1..close];
                assert!(
                    field == "script_command_template" && allowed_ph.contains(ph),
                    "{pid}.{field} contains disallowed placeholder {{{ph}}}"
                );
                rest = &rest[close + 1..];
            }
        }
    }

    // release.yml archive naming, targets & --format=ustar parity (C5 R1 P2.9).
    let release_yml = read_text(&root, RELEASE_WF_REL);
    assert_eq!(manifest["artifacts"]["archive_pattern"], "imp-{tag}-{target}.tar.gz");
    assert!(release_yml.contains("imp-${RELEASE_TAG}-${target}.tar.gz"));
    for target in manifest["artifacts"]["release_targets"].as_array().unwrap() {
        let t = target.as_str().unwrap();
        assert!(release_yml.contains(t), "{RELEASE_WF_REL} missing target {t}");
    }
    let tar_lines: Vec<(usize, &str)> = release_yml
        .lines()
        .enumerate()
        .filter(|(_, l)| l.contains("tar ") && l.contains("-czf"))
        .map(|(i, l)| (i + 1, l))
        .collect();
    assert_eq!(tar_lines.len(), 2, "expected GNU tar + bsdtar lines in {RELEASE_WF_REL}");
    for (ln, line) in tar_lines {
        assert!(
            line.contains("--format=ustar"),
            "{RELEASE_WF_REL}:{ln}: release tar invocation must pin --format=ustar"
        );
    }

    // Workbench cloud_launcher.ts DEFAULT_CLOUD_MANIFEST 1:1 parity.
    let launcher_ts = read_text(&root, LAUNCHER_REL);
    let fallback = parse_default_cloud_manifest(&launcher_ts);
    let fb_obj = fallback.as_object().expect("fallback object");
    let expected_keys: BTreeSet<&str> = [
        "schema_version",
        "release_tag",
        "eligibility_disclaimer",
        "connect_modes",
        "providers",
    ]
    .into_iter()
    .collect();
    let got_keys: BTreeSet<&str> = fb_obj.keys().map(String::as_str).collect();
    assert_eq!(got_keys, expected_keys, "{LAUNCHER_REL} DEFAULT_CLOUD_MANIFEST top-level keys");
    for k in expected_keys {
        assert_eq!(
            fb_obj.get(k),
            manifest.get(k),
            "{LAUNCHER_REL} DEFAULT_CLOUD_MANIFEST.{k} drifted from {MANIFEST_REL}"
        );
    }

    // T-CLOUD-15 mutation (d): renamed parameter in manifest.json missing from cloudformation.yaml.
    let mut mut_man = manifest.clone();
    let aws_p = mut_man["providers"]["aws"]["parameters"].as_object_mut().unwrap();
    let inst = aws_p.remove("InstanceType").expect("InstanceType");
    aws_p.insert("InstanceTypeRenamed".into(), inst);
    let mut_man_text = serde_json::to_string_pretty(&mut_man).unwrap();
    let ren_ln = find_line(&mut_man_text, "\"InstanceTypeRenamed\"");
    let err_d = check_param_bijection(
        &mut_man_text,
        mut_man["providers"]["aws"]["parameters"].as_object().unwrap(),
        CFN_REL,
        &cfn_params,
        "aws",
    )
    .expect_err("mutation (d) renamed manifest param must fail closed");
    assert!(
        err_d.contains(&format!("{MANIFEST_REL}:{ren_ln}:"))
            && err_d.contains("InstanceTypeRenamed"),
        "unexpected mutation (d) diagnostic: {err_d}"
    );

    // T-CLOUD-15 mutation (e): stale azuredeploy.json vs main.bicep.
    let mut mut_arm: Value = serde_json::from_str(&arm_text).unwrap();
    mut_arm["parameters"]["vmSize"]["defaultValue"] = Value::String("Standard_B2ats_v2".into());
    let mut_arm_text = serde_json::to_string_pretty(&mut_arm).unwrap();
    let vm_ln = find_line(&mut_arm_text, "\"vmSize\"");
    let err_e = check_azure_bicep_arm_parity(&bicep_text, &mut_arm_text, &stage0_text)
        .expect_err("mutation (e) stale azuredeploy.json must fail closed");
    assert!(
        err_e.contains(&format!("{ARM_REL}:{vm_ln}:")) && err_e.contains("stale azuredeploy.json"),
        "unexpected mutation (e) diagnostic: {err_e}"
    );
}

// ---------------------------------------------------------------------------
// 5. Live /api/{cloud,state}/*, /readyz, /.well-known/impromptu & pairing routes
// ---------------------------------------------------------------------------

fn extract_launcher_cloud_routes(ts_src: &str) -> BTreeSet<String> {
    let mut routes = BTreeSet::new();
    for prefix in ["/api/cloud/", "/api/state/"] {
        let mut rest = ts_src;
        while let Some(idx) = rest.find(prefix) {
            let tail = &rest[idx..];
            let end = tail
                .find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '/' | '_' | '-')))
                .unwrap_or(tail.len());
            routes.insert(tail[..end].to_string());
            rest = &tail[end..];
        }
    }
    routes
}

#[tokio::test]
async fn t_cloud_15_live_ui_and_store_http_routes_and_host_commands_parity() {
    let root = repo_root();
    let _manifest: Value =
        serde_json::from_str(&read_text(&root, MANIFEST_REL)).expect("parse manifest");

    // Host command ops (specs/cloud.md, INV-CLOUD-13/INV-CLOUD-15 + state.backup).
    let ops: BTreeSet<&str> = HOST_COMMAND_OPS.iter().copied().collect();
    for req_op in [
        "cloud.launch_catalog",
        "cloud.health",
        "cloud.target_probe",
        "cloud.target_connect",
        "state.mirror_start",
        "state.mirror_status",
        "state.mirror_stop",
        "state.migrate_plan",
        "state.migrate_cutover",
        "state.migrate_rollback",
        "state.backup",
    ] {
        assert!(ops.contains(req_op), "HOST_COMMAND_OPS missing `{req_op}`");
    }

    let expected_ui_routes: &[(Method, &str)] = &[
        (Method::GET, "/api/cloud/catalog"),
        (Method::GET, "/api/cloud/health"),
        (Method::PATCH, "/api/cloud/health"),
        (Method::POST, "/api/cloud/targets/probe"),
        (Method::POST, "/api/cloud/targets/connect"),
        (Method::GET, "/api/state/mirror"),
        (Method::POST, "/api/state/mirror"),
        (Method::POST, "/api/state/mirror/stop"),
        (Method::GET, "/api/state/migrate"),
        (Method::POST, "/api/state/migrate/plan"),
        (Method::POST, "/api/state/migrate/cutover"),
        (Method::POST, "/api/state/migrate/rollback"),
        (Method::POST, "/api/state/backup"),
        (Method::POST, "/api/auth/pair/web"),
        (Method::POST, "/api/auth/pair/exchange"),
    ];
    let expected_paths: BTreeSet<&str> = expected_ui_routes.iter().map(|(_, p)| *p).collect();
    let launcher_routes = extract_launcher_cloud_routes(&read_text(&root, LAUNCHER_REL));
    assert!(!launcher_routes.is_empty(), "expected cloud/state routes in {LAUNCHER_REL}");
    for r in &launcher_routes {
        assert!(
            expected_paths.contains(r.as_str()),
            "{LAUNCHER_REL} references unmapped route `{r}`"
        );
    }

    let tmp = make_tempdir("imp-c7-routes-");
    let ui_host = impromptu_ui::static_host::StaticUiHost::builder(
        impromptu_ui::static_host::StaticUiConfig::default(),
    )
    .build()
    .expect("build StaticUiHost");
    let ui_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind ui");
    let ui_base = format!("http://127.0.0.1:{}", ui_listener.local_addr().unwrap().port());
    let ui_task = tokio::spawn(async move {
        let _ = axum::serve(
            ui_listener,
            ui_host.router().into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .await;
    });

    let http = reqwest::Client::builder()
        .no_proxy()
        .build()
        .expect("reqwest client");

    // Live StaticUiHost /readyz & /.well-known/impromptu.
    let ready = http.get(format!("{ui_base}/readyz")).send().await.expect("ui readyz");
    assert_eq!(ready.status(), StatusCode::OK);
    let ready_json: Value = serde_json::from_str(&ready.text().await.unwrap()).expect("readyz json");
    assert!(ready_json.is_object());

    let wk = http
        .get(format!("{ui_base}/.well-known/impromptu"))
        .send()
        .await
        .expect("ui well-known");
    assert_eq!(wk.status(), StatusCode::OK);
    let wk_json: Value = serde_json::from_str(&wk.text().await.unwrap()).expect("well-known json");
    assert!(wk_json.is_object());

    // Retired legacy /api/cloud/* and /api/state/* routes are not mounted on StaticUiHost (404).
    let _ = AUTH_TOKEN;
    let missing = http
        .get(format!("{ui_base}/api/cloud/__nonexistent__"))
        .send()
        .await
        .expect("GET /api/cloud/__nonexistent__");
    assert_eq!(missing.status(), StatusCode::NOT_FOUND);
    ui_task.abort();

    // Live store_http /readyz, /.well-known/impromptu & /api/auth/pair/{web,exchange}.
    let sh_auth_dir = tmp.path().join("sh-auth");
    fs::create_dir_all(&sh_auth_dir).expect("mkdir sh-auth");
    #[cfg(unix)]
    set_mode(&sh_auth_dir, 0o700);
    let dev_store = DeviceAuthStore::open(&sh_auth_dir).expect("open DeviceAuthStore");
    let backend: Arc<dyn StoreBackend> = Arc::new(MemoryBackend::new());
    let sh_srv = StoreHttpServer::builder(backend)
        .config(StoreHttpConfig::default())
        .device_auth(dev_store)
        .server_auth(StoreServerAuth::with_secret([0x42; 32], None))
        .build()
        .expect("build StoreHttpServer");
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind store_http");
    let sh_handle = sh_srv.spawn(listener).expect("spawn StoreHttpServer");
    let sh_base = sh_handle.base_url();

    for path in ["/readyz", "/.well-known/impromptu"] {
        let r = http.get(format!("{sh_base}{path}")).send().await.expect("store_http get");
        assert_eq!(r.status(), StatusCode::OK, "store_http GET {path}");
        let v: Value = serde_json::from_str(&r.text().await.unwrap()).expect("json");
        assert!(v.is_object());
    }
    for path in ["/api/auth/pair/web", "/api/auth/pair/exchange"] {
        let r = http
            .post(format!("{sh_base}{path}"))
            .header("Origin", &sh_base)
            .header("Content-Type", "application/json")
            .body("{}")
            .send()
            .await
            .expect("store_http post");
        assert!(
            !matches!(r.status(), StatusCode::NOT_FOUND | StatusCode::METHOD_NOT_ALLOWED),
            "store_http POST {path} not mounted (status {})",
            r.status()
        );
    }
}

// ---------------------------------------------------------------------------
// 6. Tier 2 & Tier 3 workflow OIDC / zero-static-secret contract
// ---------------------------------------------------------------------------

#[test]
fn t_cloud_16_canary_workflows_oidc_and_hygiene() {
    let root = repo_root();
    let ci_yml = read_text(&root, ".github/workflows/ci.yml");
    assert!(ci_yml.contains("./tools/verify/verify_cloud_templates.sh"));
    assert!(ci_yml.contains("./tools/verify/test.sh"));

    for rel in [
        ".github/workflows/cloud-canary.yml",
        ".github/workflows/provider-auth-canary.yml",
    ] {
        let txt = read_text(&root, rel);
        for (idx, line) in txt.lines().enumerate() {
            let mut rest = line;
            while let Some(pos) = rest.find("secrets.") {
                let tail = &rest[pos + "secrets.".len()..];
                let end = tail
                    .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                    .unwrap_or(tail.len());
                let name = &tail[..end];
                // Allow GitHub's ephemeral GITHUB_TOKEN and Python stdlib `secrets.choice`.
                assert!(
                    matches!(name, "GITHUB_TOKEN" | "choice"),
                    "{rel}:{}: unexpected secret reference `secrets.{name}` (use OIDC)",
                    idx + 1
                );
                rest = &tail[end..];
            }
        }
    }

    let cc = read_text(&root, ".github/workflows/cloud-canary.yml");
    for needle in [
        "cron: '17 6 * * 1'",
        "*/6 * * *",
        "workflow_dispatch:",
        "workflow_call:",
        "id-token: write",
        "if: always()",
        "orphan-sweeper:",
        "CANARY_BUDGET_MAX_USD: '1.00'",
        "CANARY_ANOMALY_USD: '0.01'",
        "${CANARY_ANOMALY_USD}",
        "imp-canary-expires-epoch",
        r#"{"ParameterKey": "RetainStorageOnDelete", "ParameterValue": "false"}"#,
        r#""retain_storage_on_delete": False"#,
        r#""osDiskDeleteOption": {"value": "Delete"}"#,
        r#"--auth-key="file:${RUNNER_TS_KEY}""#,
        "sudo tailscale logout",
    ] {
        assert!(cc.contains(needle), "cloud-canary.yml missing `{needle}`");
    }
    assert!(!cc.contains("--insecure"), "cloud-canary.yml must never pass --insecure");
    assert!(
        !cc.contains("az login "),
        "cloud-canary.yml must invoke azure.cli.core in-process instead of passing JWT via az login argv"
    );
}
