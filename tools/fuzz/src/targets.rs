//! Untrusted-input fuzz target implementations across Impromptu's OSS boundary crates.
//!
//! Each `fuzz_<name>(data: &[u8])` feeds arbitrary bytes (raw, UTF-8/lossy, and deterministically
//! split sub-slices) into the crate's real parser, decoder, wire-protocol, auth, URI, SQL, TOML,
//! JSON5, YAML, Markdown, JS, image, or archive boundary, asserting zero panics, zero OOB/overflow,
//! and fail-closed security invariants.

use flate2::write::GzEncoder;
use flate2::Compression;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Write as _;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::path::{Component, Path};
use std::str::FromStr as _;
use std::time::{Duration, Instant};
use tempfile::TempDir;

const MAX_INPUT_BYTES: usize = 65_536;
const FIXED_SECRET: [u8; 32] = [0x5a; 32];

thread_local! {
    static SCRATCH_DIR: TempDir = tempfile::tempdir().expect("create fuzz scratch tempdir");
}

/// A single `(target_name, boundary_crate_name, entrypoint)` registration.
pub type FuzzTarget = (&'static str, &'static str, fn(&[u8]));

/// Registry of `(target_name, boundary_crate_name, entrypoint)`.
pub const TARGETS: &[FuzzTarget] = &[
    ("fuzz_impromptu", "impromptu", fuzz_impromptu),
    ("fuzz_acp", "impromptu_acp", fuzz_acp),
    ("fuzz_agents", "impromptu_agents", fuzz_agents),
    ("fuzz_claude", "impromptu_claude", fuzz_claude),
    ("fuzz_codemode", "impromptu_codemode", fuzz_codemode),
    ("fuzz_codex", "impromptu_codex", fuzz_codex),
    ("fuzz_computer", "impromptu_computer", fuzz_computer),
    ("fuzz_core", "impromptu_core", fuzz_core),
    ("fuzz_cos", "impromptu_cos", fuzz_cos),
    ("fuzz_eval", "impromptu_eval", fuzz_eval),
    ("fuzz_flywheel", "impromptu_flywheel", fuzz_flywheel),
    ("fuzz_gemini", "impromptu_gemini", fuzz_gemini),
    ("fuzz_github", "impromptu_github", fuzz_github),
    ("fuzz_grok", "impromptu_grok", fuzz_grok),
    ("fuzz_mcp", "impromptu_mcp", fuzz_mcp),
    ("fuzz_media", "impromptu_media", fuzz_media),
    ("fuzz_net", "impromptu_net", fuzz_net),
    ("fuzz_permissions", "impromptu_permissions", fuzz_permissions),
    ("fuzz_postgres_store", "impromptu_postgres_store", fuzz_postgres_store),
    ("fuzz_services", "impromptu_services", fuzz_services),
    ("fuzz_shell", "impromptu_shell", fuzz_shell),
    ("fuzz_skills", "impromptu_skills", fuzz_skills),
    ("fuzz_slack", "impromptu_slack", fuzz_slack),
    ("fuzz_speech2text", "impromptu_speech2text", fuzz_speech2text),
    ("fuzz_store", "impromptu_store", fuzz_store),
    ("fuzz_store_http", "impromptu_store_http", fuzz_store_http),
    ("fuzz_swarm", "impromptu_swarm", fuzz_swarm),
    ("fuzz_tape", "impromptu_tape", fuzz_tape),
    ("fuzz_ui", "impromptu_ui", fuzz_ui),
    ("fuzz_ui_manifest", "impromptu_ui_manifest", fuzz_ui_manifest),
];

fn split_two(data: &[u8]) -> (&[u8], &[u8]) {
    if let Some(pos) = data.iter().position(|&b| b == 0) {
        (&data[..pos], &data[pos + 1..])
    } else {
        data.split_at(data.len() / 2)
    }
}

fn take_u64(data: &[u8]) -> u64 {
    let mut bytes = [0u8; 8];
    let n = data.len().min(8);
    bytes[..n].copy_from_slice(&data[..n]);
    u64::from_le_bytes(bytes)
}

fn take_i64(data: &[u8]) -> i64 {
    take_u64(data) as i64
}

fn take_f64(data: &[u8]) -> f64 {
    f64::from_bits(take_u64(data))
}

fn take_ip(data: &[u8]) -> IpAddr {
    if data.len() >= 16 {
        let mut b = [0u8; 16];
        b.copy_from_slice(&data[..16]);
        IpAddr::V6(Ipv6Addr::from(b))
    } else {
        let mut b = [0u8; 4];
        let n = data.len().min(4);
        b[..n].copy_from_slice(&data[..n]);
        IpAddr::V4(Ipv4Addr::from(b))
    }
}

fn has_parent_or_root(rel: &str) -> bool {
    Path::new(rel).components().any(|c| {
        matches!(
            c,
            Component::ParentDir | Component::RootDir | Component::Prefix(_)
        )
    })
}

fn gzip_bytes(raw: &[u8]) -> Vec<u8> {
    let mut enc = GzEncoder::new(Vec::new(), Compression::none());
    let _ = enc.write_all(raw);
    enc.finish().unwrap_or_default()
}

/// `impromptu` (`imp/`): CLI schema/env parsing, JSON-schema DTS codegen, and `.tar.gz` package
/// archive extraction (both raw gzip bytes and gzip-wrapped raw tar bytes) with escape checks.
pub fn fuzz_impromptu(data: &[u8]) {
    if data.len() > MAX_INPUT_BYTES {
        return;
    }
    let text = String::from_utf8_lossy(data);
    // `parse_output_schema` reads `raw` from disk whenever `!raw.trim().starts_with('{')`.
    // Never pass arbitrary fuzzed text as a host path (e.g. `/dev/zero` or a FIFO); route
    // non-inline inputs through a confined file inside `SCRATCH_DIR` instead.
    if text.trim().starts_with('{') {
        let _ = impromptu::cli::parse_output_schema(&text);
    } else {
        SCRATCH_DIR.with(|dir| {
            let schema_path = dir.path().join("schema.json");
            if fs::write(&schema_path, data).is_ok() {
                if let Some(path_str) = schema_path.to_str() {
                    let _ = impromptu::cli::parse_output_schema(path_str);
                }
            }
        });
    }
    if let Ok(name) = impromptu::cli::validate_cli_env_var_name("token_env", &text) {
        assert!(!name.is_empty() && !name.contains('=') && !name.contains('\0'));
    }
    let _ = impromptu::pkg::generate_dts_from_schema("FuzzRoot", data);

    // Exercise package archive extraction in a confined reusable scratch dir (zero path escape).
    let archive_payload = if data.starts_with(&[0x1f, 0x8b]) {
        data.to_vec()
    } else if data.len() >= 64 {
        gzip_bytes(data)
    } else {
        return;
    };
    SCRATCH_DIR.with(|dir| {
        let jail = dir.path().join("imp_jail");
        let _ = fs::create_dir_all(&jail);
        let tgz = dir.path().join("in.tgz");
        let stage = jail.join("stage");
        let _ = fs::remove_dir_all(&stage);
        if fs::write(&tgz, &archive_payload).is_ok() {
            let _ = impromptu::pkg::archive::extract_package_archive(&tgz, &stage);
            for entry in fs::read_dir(&jail).expect("read imp_jail") {
                let fname = entry.expect("read imp_jail entry").file_name();
                assert!(
                    fname == "stage",
                    "archive extraction escaped stage dir into jail: {fname:?}"
                );
            }
            for entry in fs::read_dir(dir.path()).expect("read scratch dir") {
                let fname = entry.expect("read scratch entry").file_name();
                assert!(
                    fname == "imp_jail"
                        || fname == "in.tgz"
                        || fname == "schema.json"
                        || fname == "fuzz.tape.jsonl",
                    "archive extraction escaped jail into scratch dir: {fname:?}"
                );
            }
        }
        let _ = fs::remove_dir_all(&stage);
    });
}

/// `impromptu_acp`: ACP JSON-RPC 2.0 line parser, session-update accumulator, TOML manifest & config.
pub fn fuzz_acp(data: &[u8]) {
    if data.len() > MAX_INPUT_BYTES {
        return;
    }
    let text = String::from_utf8_lossy(data);
    if let Ok(s) = std::str::from_utf8(data) {
        let _ = impromptu_acp::protocol::parse_jsonrpc_line(s);
    }
    let _ = impromptu_acp::protocol::parse_jsonrpc_line(&text);
    let _ = impromptu_acp::config::runtime_config_schema_from_manifest(&text);
    let _ = impromptu_acp::config::manifest_setup_from_toml(&text);
    let _ = impromptu_acp::presets::BuiltinPreset::parse(&text);

    if let Ok(val) = serde_json::from_slice::<Value>(data) {
        let _ = impromptu_acp::config::AcpRuntimeConfig::parse_value(&val, "plugins.acp");
        let mut acc = impromptu_acp::protocol::TurnAccumulator::new();
        let _ = acc.ingest_session_update(&val, None);
        acc.ingest_quota_status(&val);
        if let Ok(init) =
            serde_json::from_value::<impromptu_acp::protocol::InitializeResponse>(val.clone())
        {
            let _ = impromptu_acp::protocol::validate_negotiated_version(&init);
        }
        if let Ok(err) = serde_json::from_value::<impromptu_acp::protocol::AcpRpcError>(val) {
            let _ = impromptu_acp::protocol::classify_acp_error(&err);
        }
    }
}

/// `impromptu_agents` (`agent/`): pure shell permission classifier, external MCP auth/UUID/Origin
/// & token-registry validators, TOML/JSON agent config & runtime schema validation, checkpoint
/// relative paths, hook/usage/MCP-bridge parsers (strictly zero host FS, network, DNS, or env I/O).
pub fn fuzz_agents(data: &[u8]) {
    use impromptu_agents::mcp_external::{
        derive_session_agent_name, hash_bearer_token, is_origin_allowed, normalize_origin,
        parse_token_sha256_hex, validate_bearer_token, validate_display_name,
        validate_external_agent_name, McpTokenRegistryFile, SessionUuid, MAX_DISPLAY_NAME_BYTES,
        MIN_MCP_BEARER_TOKEN_BYTES,
    };
    use impromptu_agents::permission_policy::{
        classify_shell_permission, is_known_shell_tool_name, is_provably_read_only_shell_command,
        is_workspace_scoped_non_destructive_shell_command, ShellPermissionMatch,
    };

    if data.len() > MAX_INPUT_BYTES {
        return;
    }
    let text = String::from_utf8_lossy(data);
    let (raw_a, raw_b) = split_two(data);
    let a = String::from_utf8_lossy(raw_a);
    let b = String::from_utf8_lossy(raw_b);

    // 1. Shell permission policy (pure lexical checks; never creates `nonexistent-ws`).
    let _ = is_known_shell_tool_name(&text);
    let ro = is_provably_read_only_shell_command(&text);
    let ws = SCRATCH_DIR.with(|dir| dir.path().join("nonexistent-ws"));
    let ws_ok = is_workspace_scoped_non_destructive_shell_command(&text, None, &ws);
    if ro {
        assert!(!text.is_empty() && text.len() <= 4096);
        assert!(ws_ok, "read-only command must also be workspace-scoped");
    } else {
        assert!(
            !is_workspace_scoped_non_destructive_shell_command(&text, None, Path::new("/")),
            "filesystem root must never scope a non-read-only command"
        );
        assert!(
            !is_workspace_scoped_non_destructive_shell_command(&text, None, Path::new("rel-ws")),
            "relative workspace root must never scope a non-read-only command"
        );
    }
    if ws_ok {
        assert!(!text.chars().any(|c| c.is_control() && c != '\t'));
        assert!(
            !text.contains('`')
                && !text.contains("$(")
                && !text.contains("${")
                && !text.contains("[REDACTED")
        );
    }
    let ro_a = is_provably_read_only_shell_command(&a);
    let ws_cwd_ok = is_workspace_scoped_non_destructive_shell_command(&a, Some(Path::new(&*b)), &ws);
    if ro_a {
        assert!(ws_cwd_ok);
    }

    // 2. External MCP session UUIDs, principals, tokens, and Origin checks (no `load_token_registry`).
    let check_uuid = |raw: &str, label: &str| {
        if let Ok(uuid) = SessionUuid::parse(raw) {
            let s = uuid.as_str();
            assert_eq!(s.len(), 36);
            assert_eq!(s, s.to_ascii_lowercase());
            assert_ne!(s, "00000000-0000-0000-0000-000000000000");
            assert_ne!(s, "ffffffff-ffff-ffff-ffff-ffffffffffff");
            assert_eq!(SessionUuid::parse(s).as_ref().map(SessionUuid::as_str), Ok(s));
            if let Ok(derived) = derive_session_agent_name(label, &FIXED_SECRET, &uuid) {
                assert_eq!(
                    validate_external_agent_name(&derived).as_deref(),
                    Ok(derived.as_str())
                );
                assert_ne!(derived, "lead");
            }
        }
    };
    check_uuid(&text, &b);
    check_uuid(&a, &b);
    let fixed_uuid =
        SessionUuid::parse("01941f29-7c00-7000-8000-000000000001").expect("valid fixed UUIDv7");
    if let Ok(derived) = derive_session_agent_name(&text, &FIXED_SECRET, &fixed_uuid) {
        assert_eq!(
            validate_external_agent_name(&derived).as_deref(),
            Ok(derived.as_str())
        );
    }
    if let Ok(name) = validate_external_agent_name(&text) {
        assert!(!name.is_empty() && name != "lead");
    }
    if let Ok(disp) = validate_display_name(Some(&text), "fallback") {
        assert!(disp.len() <= MAX_DISPLAY_NAME_BYTES);
        assert!(!disp.chars().any(char::is_control));
    }
    let tok_res = validate_bearer_token(&text);
    if let Ok(tok) = tok_res {
        assert!(tok.len() >= MIN_MCP_BEARER_TOKEN_BYTES && tok.is_ascii());
    }
    assert_eq!(tok_res.is_ok(), hash_bearer_token(&text).is_ok());
    let _ = parse_token_sha256_hex(&text);

    let mut allowed = BTreeSet::new();
    if let Ok(norm_b) = normalize_origin(&b) {
        allowed.insert(norm_b);
    }
    let norm_res = normalize_origin(&text);
    if let Ok(ref orig) = norm_res {
        assert!(orig.starts_with("http://") || orig.starts_with("https://"));
        assert!(!orig.contains(['*', '@', '?', '#', '\\']));
        assert_eq!(normalize_origin(orig).as_deref(), Ok(orig.as_str()));
    }
    let ip = take_ip(data);
    let origin_ok = is_origin_allowed(&text, ip, &allowed);
    if norm_res.is_err() {
        assert!(!origin_ok, "malformed Origin must never be allowed");
    }
    let _ = is_origin_allowed(&a, IpAddr::V4(Ipv4Addr::LOCALHOST), &allowed);

    // 3. Config/manifest, checkpoint path, hook, usage, and MCP-bridge validators.
    if let Ok(cfg) = impromptu_agents::AgentsConfigSet::from_toml_str(&text) {
        assert!(cfg.coordinator.default_interaction_timeout_ms >= 1);
        assert!(cfg.coordinator.max_stop_continuations <= 16);
        assert!(cfg.coordinator.max_spawn_depth <= 16);
    }
    let _ = impromptu_agents::normalize_agent_principal(&text);
    let _ = impromptu_agents::normalize_channel_slug(&text);
    let _ = impromptu_agents::normalize_channel_scope(&text);
    let _ = impromptu_agents::normalize_standing_handle(&a, &b);
    if let Ok(rel) = impromptu_agents::normalize_workspace_rel_path(&text) {
        assert!(!rel.is_empty() && !has_parent_or_root(&rel));
        assert!(!rel.contains('\0') && !rel.contains('\\'));
    }
    let _ = impromptu_agents::HookEventKind::parse(&text);
    let _ = impromptu_agents::parse_subscribed_hooks(&[a.to_string(), b.to_string()]);
    let _ = impromptu_agents::validate_key_fp8(&text);
    let _ = impromptu_agents::validate_bucket_key_str(&text);
    let _ = impromptu_agents::ValidatedOrigin::parse(&text);
    let _ = impromptu_agents::is_forbidden_mcp_capability(&text);
    let _ = impromptu_agents::is_forbidden_mcp_tool(&text);
    let _ = impromptu_agents::validate_queued_input_id(&text);

    if let Ok(val) = serde_json::from_slice::<Value>(data) {
        for (tool, scope) in [
            ("bash", None),
            ("bash", Some(&*b)),
            ("bash", Some("mcp:fuzz")),
            (&*a, None),
            (&*a, Some(&*b)),
        ] {
            let matched = classify_shell_permission(tool, scope, &val);
            if scope.is_some_and(|s| s.trim().starts_with("mcp:")) {
                assert!(!matches!(matched, ShellPermissionMatch::Shell(_)));
            }
            if let ShellPermissionMatch::Shell(inv) = matched {
                assert!(!inv.command.trim().is_empty() && !inv.command.contains("[REDACTED"));
                let _ = is_workspace_scoped_non_destructive_shell_command(
                    &inv.command,
                    inv.cwd.as_deref().map(Path::new),
                    &ws,
                );
            }
        }
        if let Ok(cfg) = impromptu_agents::AgentsConfigSet::from_root_value(&val) {
            assert!(cfg.coordinator.default_interaction_timeout_ms >= 1);
            assert!(cfg.coordinator.max_stop_continuations <= 16);
            assert!(cfg.coordinator.max_spawn_depth <= 16);
        }
        let _ = impromptu_agents::validate_runtime_config_schema("fuzz", &val);
        let _ = impromptu_agents::validate_runtime_config("fuzz", &val, &val, "plugins.fuzz");
        let _ = impromptu_agents::validate_runtime_config_layer("fuzz", &val, &val, "plugins.fuzz");
        let _ = impromptu_agents::merge_runtime_config(&[("base", &val), ("overlay", &val)]);
        let _ = impromptu_agents::HookDecision::from_callback_value(&val);
        if let Ok(mut reg) = serde_json::from_value::<McpTokenRegistryFile>(val) {
            let _ = reg.validate_and_normalize();
        }
    }
    if let (Ok(va), Ok(vb)) = (
        serde_json::from_slice::<Value>(raw_a),
        serde_json::from_slice::<Value>(raw_b),
    ) {
        let _ = impromptu_agents::validate_runtime_config("fuzz", &va, &vb, "plugins.fuzz");
        let _ = impromptu_agents::validate_runtime_config_layer("fuzz", &va, &vb, "plugins.fuzz");
        let _ = impromptu_agents::merge_runtime_config(&[("base", &va), ("overlay", &vb)]);
    }
}

/// `impromptu_claude`: Claude `stream-json` NDJSON parser, RFC 3339 timestamps, usage, and config.
pub fn fuzz_claude(data: &[u8]) {
    if data.len() > MAX_INPUT_BYTES {
        return;
    }
    let text = String::from_utf8_lossy(data);
    let cred = impromptu_claude::subscription_credential(Some("fuzz-acct"), Some("pro"), &[]);
    let cfg = impromptu_claude::StreamParserConfig {
        session_id: "s-fuzz".to_string(),
        agent_id: "claude".to_string(),
        task_id: None,
        host: "fuzz-host".to_string(),
        default_model: "sonnet".to_string(),
        credential: cred.clone(),
        max_stop_continuations: 2,
        single_gate_mcp_servers: BTreeSet::from(["impromptu".to_string()]),
        denied_tools: BTreeSet::new(),
        always_ask_tools: BTreeSet::new(),
        redactor: impromptu_claude::LiteralRedactor::new(),
    };
    let mut parser = impromptu_claude::ClaudeStreamParser::new(cfg, "native-1".to_string(), 1);
    for line in text.lines().take(32) {
        let _ = parser.ingest_line(line, take_i64(data));
    }
    let _ = impromptu_claude::usage::parse_rfc3339_ms(&text);
    let _ = impromptu_claude::usage::normalize_account_slug(Some(&text));
    let _ = impromptu_claude::usage::classify_context_tier(take_u64(data));
    if let Ok(val) = serde_json::from_slice::<Value>(data) {
        let _ = impromptu_claude::usage::extract_disjoint_tokens(&val);
        let _ = impromptu_claude::usage::parse_rate_limit_event(&val, &cred, 1_000);
        let _ = impromptu_claude::ClaudeRuntimeConfig::from_json_value("plugins.claude", &val);
    }
}

/// `impromptu_codemode`: bounded `boa_engine` JS predicate sandbox, glob/keyword search, & config.
pub fn fuzz_codemode(data: &[u8]) {
    if data.len() > MAX_INPUT_BYTES {
        return;
    }
    let text = String::from_utf8_lossy(data);
    let (a, b) = split_two(data);
    let catalog = vec![impromptu_codemode::contract::ToolDescriptor {
        name: "read_file".to_string(),
        description: "Read a file".to_string(),
        door: impromptu_core::tool::DoorClass::Read,
        tags: vec!["fs".to_string()],
        plugin: Some("fs".to_string()),
        parameters: json!({ "type": "object" }),
    }];
    let args = impromptu_codemode::contract::ToolSearchArgs {
        query: Some(String::from_utf8_lossy(a).into_owned()),
        name_pattern: Some(String::from_utf8_lossy(b).into_owned()),
        ..Default::default()
    };
    let _ = impromptu_codemode::search::filter_tools_structured(&catalog, &args);

    if let Ok(parsed_args) =
        serde_json::from_slice::<impromptu_codemode::contract::ToolSearchArgs>(data)
    {
        let _ = impromptu_codemode::search::filter_tools_structured(&catalog, &parsed_args);
    }
    if let Ok(cfg) = serde_json::from_slice::<impromptu_codemode::contract::CodeModeConfig>(data) {
        let _ = cfg.validate();
    }

    let cfg = impromptu_codemode::contract::CodeModeConfig {
        timeout_ms: 5,
        max_loop_iterations: 32,
        max_recursion_depth: 12,
        max_stack_size: 256,
        max_code_bytes: 256,
        ..Default::default()
    };
    let cancel = impromptu_core::CancellationToken::new();
    let deadline = Instant::now() + Duration::from_millis(5);
    let res = impromptu_codemode::evaluate_predicate_sync(catalog, &text, &cfg, deadline, &cancel);
    if text.trim().is_empty() || text.len() > cfg.max_code_bytes {
        assert!(res.is_err(), "empty or oversized JS predicate must fail closed");
    }
}

/// `impromptu_codex`: Codex app-server JSON-RPC parser, server interactions, usage, and config.
pub fn fuzz_codex(data: &[u8]) {
    if data.len() > MAX_INPUT_BYTES {
        return;
    }
    let text = String::from_utf8_lossy(data);
    let _ = impromptu_codex::protocol::parse_inbound_jsonrpc(&text);
    let _ = impromptu_codex::config::validate_mcp_server_name(&text);
    let _ = impromptu_codex::usage::normalize_account_slug(&text);
    let _ = impromptu_codex::usage::normalize_limit_slug(&text);
    if let Ok(val) = serde_json::from_slice::<Value>(data) {
        let _ = impromptu_codex::protocol::parse_thread_open_response(&val);
        let _ = impromptu_codex::protocol::parse_turn_start_response(&val);
        let _ = impromptu_codex::protocol::extract_thread_id(&val);
        let _ = impromptu_codex::protocol::extract_turn_id(&val);
        let method = val
            .get("method")
            .and_then(Value::as_str)
            .unwrap_or("item/commandExecution/requestApproval");
        let _ = impromptu_codex::protocol::parse_server_interaction(
            "int-1".to_string(),
            method,
            &val,
        );
        let _ = impromptu_codex::usage::parse_codex_account(&val);
        let _ = impromptu_codex::usage::parse_codex_rate_limits(&val);
        let _ = impromptu_codex::usage::parse_codex_token_usage(&val);
        let _ = impromptu_codex::config::CodexRuntimeConfig::from_json_value(&val);
    }
}

/// `impromptu_computer`: bounded PNG decode, UTF-8 framing/truncation, coords, SSRF/IP & net grants.
pub fn fuzz_computer(data: &[u8]) {
    if data.len() > MAX_INPUT_BYTES {
        return;
    }
    let text = String::from_utf8_lossy(data);
    let (a, b) = split_two(data);
    let sa = String::from_utf8_lossy(a);
    let sb = String::from_utf8_lossy(b);

    let png_res = impromptu_computer::imaging::decode_png_bytes(data);
    if !data.starts_with(b"\x89PNG\r\n\x1a\n") {
        assert!(png_res.is_err(), "non-PNG bytes must fail closed");
    }
    let _ = impromptu_computer::imaging::decode_png_base64(&text);
    let _ = impromptu_computer::framing::sanitize_untrusted_text(&text);
    let max_b = (take_u64(data) as usize) % 512;
    let trunc = impromptu_computer::framing::truncate_utf8(&text, max_b);
    assert!(trunc.len() <= max_b, "truncate_utf8 exceeded max_bytes");

    let _ = impromptu_computer::coords::NormPoint::new(take_f64(a), take_f64(b));
    let _ = impromptu_computer::config::validate_profile_name(&text);
    let _ = impromptu_computer::net_grants::normalize_net_grant_target(&text);
    let _ = impromptu_computer::net_grants::net_grant_covers_target(&sa, &sb);
    let _ = impromptu_computer::net_grants::net_deny_matches_target(&sa, &sb);
    let _ = impromptu_computer::policy::is_untrusted_url(&text, false);
    let _ = impromptu_computer::policy::is_metadata_host(&text);
    let _ = impromptu_computer::policy::is_private_or_loopback_host(&text);
    let ip = take_ip(data);
    let _ = impromptu_computer::policy::canonical_ip_addr(ip);
    let _ = impromptu_computer::policy::is_metadata_ip(ip);
    let _ = impromptu_computer::policy::is_private_or_loopback_ip(ip);
}

/// `impromptu_core`: TOML/JSON5 config parsing, plugin/package manifests, semver, paths, redaction.
pub fn fuzz_core(data: &[u8]) {
    if data.len() > MAX_INPUT_BYTES {
        return;
    }
    let text = String::from_utf8_lossy(data);
    for fmt in [Some("toml"), Some("json5"), Some("json"), None] {
        if let Ok(val) = impromptu_core::pkg::runtime::parse_config_str(fmt, &text) {
            assert!(val.is_object(), "parsed config root must be an object");
            let _ = impromptu_core::pkg::runtime::strip_json_nulls(&val);
            let _ = impromptu_core::pkg::runtime::find_unresolved_redacted(&val, "");
            let _ = impromptu_core::redact::redact_json(&val);
        }
    }
    SCRATCH_DIR.with(|dir| {
        let plugin_root = dir.path().join("nonexistent-plugin");
        let _ =
            impromptu_core::plugin::parse_plugin_manifest_str("fuzz", &plugin_root, &text, None);
    });
    if let Ok(pkg) = impromptu_core::pkg::parse_package_manifest_str(&text) {
        let _ = impromptu_core::pkg::validate_package_manifest(
            &pkg,
            impromptu_core::pkg::TrustRing::Ring2,
            &[],
            false,
        );
    }
    let _ = impromptu_core::pkg::parse_strict_semver(&text, "version");
    let _ = impromptu_core::pkg::validate_package_name(&text, false, false);
    let _ = impromptu_core::pkg::runtime::is_loopback_host(&text);
    let _ = impromptu_core::pkg::runtime::is_loopback_addr(&text);
    let _ = impromptu_core::pkg::runtime::fold_lexical_path(Path::new(text.as_ref()));
    let _ = impromptu_core::pkg::runtime::manifest_declares_store_scope(&text);
    let _ = impromptu_core::parse_env_string_list(&text);
    let _ = impromptu_core::redact::redact_secrets(&text);
}

/// `impromptu_cos`: `cos.toml` manifest parsing/validation, trust-ring gating, and probe responses.
pub fn fuzz_cos(data: &[u8]) {
    if data.len() > MAX_INPUT_BYTES {
        return;
    }
    let text = String::from_utf8_lossy(data);
    let _ = impromptu_cos::manifest::parse_cos_manifest_str(&text);
    let _ = impromptu_cos::manifest::parse_and_validate_cos_manifest(
        &text,
        impromptu_core::pkg::TrustRing::Ring1a,
        None,
    );
    let _ = impromptu_cos::manifest::parse_and_validate_cos_manifest(
        &text,
        impromptu_core::pkg::TrustRing::Ring2,
        Some("fuzz"),
    );
    assert!(
        impromptu_cos::manifest::parse_and_validate_cos_manifest(
            &text,
            impromptu_core::pkg::TrustRing::Ring3b,
            None,
        )
        .is_err(),
        "tainted Ring3b cos manifest must always fail closed"
    );
    if let Ok(val) = serde_json::from_slice::<Value>(data) {
        let _ = impromptu_cos::contributor::validate_probe_response(&val);
    }
}

/// `impromptu_eval`: Harbor splits TOML, env-default expansion, frontmatter, and event telemetry.
pub fn fuzz_eval(data: &[u8]) {
    if data.len() > MAX_INPUT_BYTES {
        return;
    }
    let text = String::from_utf8_lossy(data);
    let _ = impromptu_eval::harbor::SplitsFile::parse_str(&text, "fuzz.toml");
    let _ = impromptu_eval::protocol_spec::EvalWorkspaceMode::parse(&text);
    let env = BTreeMap::from([("MODEL".to_string(), "test-model".to_string())]);
    let _ = impromptu_eval::protocol_spec::expand_env_default(&text, &env);
    let _ = impromptu_eval::skill_suite::parse_instruction_frontmatter(&text);
    let _ = impromptu_eval::types::is_valid_harbor_task_id(&text);
    let _ = impromptu_eval::types::is_valid_env_key(&text);
    let _ = impromptu_eval::runner::is_runner_only_eval_env_key(&text);
    if let Ok(val) = serde_json::from_slice::<Value>(data) {
        let events = match val {
            Value::Array(items) => items,
            other => vec![other],
        };
        let _ = impromptu_eval::runner::extract_phase_quality_from_events(
            &events,
            take_u64(data),
            None,
            None,
        );
    }
}

/// `impromptu_flywheel`: git diff byte parser, commit/path validators, capture URLs & viewports.
pub fn fuzz_flywheel(data: &[u8]) {
    if data.len() > MAX_INPUT_BYTES {
        return;
    }
    let text = String::from_utf8_lossy(data);
    if let Ok((_, canonical_paths)) = impromptu_flywheel::diff_stat::parse_git_diff_stats(data) {
        for p in &canonical_paths {
            assert!(
                !has_parent_or_root(p),
                "canonical diff path must stay relative: {p:?}"
            );
        }
    }
    let _ = impromptu_flywheel::diff_stat::is_valid_commit_id(&text);
    let _ = impromptu_flywheel::diff_stat::parse_jj_full_commit_line(&text, "@");
    if let Ok(p) = impromptu_flywheel::diff_stat::validate_unquoted_diff_path(&text) {
        assert!(
            !p.is_empty()
                && !p
                    .chars()
                    .any(|c| c.is_whitespace() || c.is_control() || c == '"' || c == '\\'),
            "invalid unquoted diff path accepted: {p:?}"
        );
    }
    let _ = impromptu_flywheel::capture::normalize_capture_base_url(&text);
    let _ = impromptu_flywheel::capture::parse_capture_paths(&text);
    let _ = impromptu_flywheel::capture::parse_capture_viewports(&text);
    let _ = impromptu_flywheel::capture::parse_viewports_bounded(&text, 100, 4096, 4096);
    let _ = impromptu_flywheel::config::normalize_instance_owner_principal(Some(&text));
    if let Ok(val) = serde_json::from_slice::<Value>(data) {
        let _ = impromptu_flywheel::capture::parse_measured_dimensions(&val);
    }
}

/// `impromptu_gemini`: SSE byte framing, candidate/chunk decoding, schema sanitization, durations.
pub fn fuzz_gemini(data: &[u8]) {
    if data.len() > MAX_INPUT_BYTES {
        return;
    }
    let text = String::from_utf8_lossy(data);
    let mut buf = data.to_vec();
    let mut rep = impromptu_core::agent::ModelReply::default();
    let _ = impromptu_gemini::wire::drain_sse_bytes::<()>(&mut buf, |line| {
        if let Some(payload) = line.strip_prefix("data:") {
            if let Ok(val) = serde_json::from_str::<Value>(payload.trim()) {
                let _ = impromptu_gemini::wire::decode_gemini_chunk(&val, &mut rep, None);
            }
        }
        Ok(())
    });
    let _ = impromptu_gemini::wire::drain_sse_tail::<()>(&mut buf, |_| Ok(()));
    let _ = impromptu_gemini::parse_go_duration(&text);
    let _ = impromptu_gemini::parse_quota_reset_delay(&text);
    let _ = impromptu_gemini::is_long_term_quota_exhausted(&text);
    let _ = impromptu_gemini::retry::parse_retry_after_duration_ms(&text);
    let _ = impromptu_gemini::retry::parse_http_date_epoch_secs(&text);
    if let Ok(mut val) = serde_json::from_slice::<Value>(data) {
        let _ = impromptu_gemini::wire::decode_gemini_chunk(&val, &mut rep, None);
        if let Some(map) = val.as_object() {
            let _ = impromptu_gemini::load_gemini_config_from_root(map, None, None);
        }
        impromptu_gemini::wire::sanitize_gemini_parameters_schema(&mut val);
    }
}

/// `impromptu_github`: repo slugs, API base URLs, strict scope policy JSON, trailers, truncation.
pub fn fuzz_github(data: &[u8]) {
    if data.len() > MAX_INPUT_BYTES {
        return;
    }
    let text = String::from_utf8_lossy(data);
    let _ = impromptu_github::config::RepoSlug::parse(&text);
    let _ = impromptu_github::config::validate_api_base(&text);
    let _ = impromptu_github::scope_policy::validate_scope_id(&text);
    let _ = impromptu_github::scope_policy::GithubScopePolicy::from_json_str(&text);
    let _ = impromptu_github::guard::sanitize_inline_title(&text);
    let _ = impromptu_github::client::parse_git_trailers(&text);
    let max_b = (take_u64(data) as usize) % 512;
    let trunc = impromptu_github::client::truncate_utf8_bytes(&text, max_b);
    assert!(trunc.len() <= max_b, "truncate_utf8_bytes exceeded max_bytes");
    if let Ok(val) = serde_json::from_slice::<Value>(data) {
        let _ = impromptu_github::config::GithubPluginConfig::from_value(&val);
        let _ = impromptu_github::scope_policy::GithubScopePolicy::from_value(&val);
    }
}

/// `impromptu_grok`: incremental SSE decoding, chat/error/catalog wire parsers, model-ID
/// validation, secret redaction invariants, and pure config overlay validation.
pub fn fuzz_grok(data: &[u8]) {
    use impromptu_grok::discover::parse_models_response;
    use impromptu_grok::wire::{
        extract_error_message, parse_chat_response, supports_implicit_reasoning_effort,
        SseStreamDecoder,
    };
    use impromptu_grok::{
        load_grok_config_from_root, normalize_model_id, redact_grok_text, redact_grok_with_secret,
        validate_model_name,
    };

    if data.len() > MAX_INPUT_BYTES {
        return;
    }
    let secret = concat!("xai-", "fuzz-sentinel-0123456789");

    // Exercise incremental SSE decoding with arbitrary chunk splits and invalid UTF-8.
    let split = data.first().map_or(0, |&b| (b as usize) % data.len().max(1));
    let mut noop = |_: impromptu_core::agent::StreamChunk| {};
    let mut sink: &mut (dyn FnMut(impromptu_core::agent::StreamChunk) + Send) = &mut noop;
    let mut dec = SseStreamDecoder::new("grok-4.7", Some(secret), Instant::now());
    let (head, tail) = data.split_at(split);
    match dec
        .feed_bytes(head, &mut sink)
        .and_then(|()| dec.feed_bytes(tail, &mut sink))
    {
        Ok(()) => {
            if let Err(err) = dec.finish(&mut sink) {
                assert!(!err.to_string().contains(secret));
            }
        }
        Err(err) => assert!(!err.to_string().contains(secret)),
    }

    // Exercise boundary parsers, model-ID validation, and secret redaction invariants.
    let text = String::from_utf8_lossy(data);
    let _ = normalize_model_id(&text);
    let _ = supports_implicit_reasoning_effort(&text);
    if let Ok(bare) = validate_model_name(&text) {
        assert!(!bare.is_empty() && !bare.starts_with('-'));
        assert!(!bare
            .split('/')
            .any(|seg| seg.is_empty() || seg == "." || seg == ".."));
    }
    let scrubbed = redact_grok_with_secret(&text, Some(secret));
    assert!(!scrubbed.contains(secret));
    let _ = redact_grok_text(&text);
    let err_msg = extract_error_message(&text, Some(secret));
    assert!(!err_msg.contains(secret));
    if text.len() <= 4096 {
        let with_secret = format!("{text}{secret}");
        assert!(!redact_grok_with_secret(&with_secret, Some(secret)).contains(secret));
        assert!(!extract_error_message(&with_secret, Some(secret)).contains(secret));
    }
    if let Err(err) = parse_chat_response("grok-4.7", &text, Some(secret)) {
        assert!(!err.to_string().contains(secret));
    }
    if let Ok(val) = serde_json::from_slice::<Value>(data) {
        if let Ok(models) = parse_models_response(&val) {
            assert!(models.len() <= 256);
        }
        if let Some(map) = val.as_object() {
            if let Ok(cfg) = load_grok_config_from_root(map, None, None) {
                if cfg.allow_unauthenticated {
                    assert!(cfg.base_url.is_some());
                }
                if let Ok(serialized) = serde_json::to_value(&cfg) {
                    if let Some(obj) = serialized.as_object() {
                        assert!(!obj.contains_key("api_key"));
                        assert!(!obj.contains_key("headers"));
                    }
                }
            }
        }
    }
}

/// `impromptu_mcp`: HTTP URL TLS/loopback guard, resource URIs, names, UTF-8 guard, & wire JSON.
pub fn fuzz_mcp(data: &[u8]) {
    if data.len() > MAX_INPUT_BYTES {
        return;
    }
    let text = String::from_utf8_lossy(data);
    if let Ok(url) = impromptu_mcp::config::validate_http_url("fuzz", &text, false) {
        assert!(
            matches!(url.scheme(), "https" | "http"),
            "unexpected MCP URL scheme: {}",
            url.scheme()
        );
    }
    let _ = impromptu_mcp::config::validate_server_name(&text);
    let _ = impromptu_mcp::config::validate_tool_name(&text);
    let _ = impromptu_mcp::config::validate_resource_uri(&text);
    let max_b = (take_u64(data) as usize) % 512;
    let (trunc, _) = impromptu_mcp::guard::truncate_utf8(&text, max_b);
    assert!(trunc.len() <= max_b, "mcp truncate_utf8 exceeded max_bytes");
    if let Ok(val) = serde_json::from_slice::<Value>(data) {
        let _ = impromptu_mcp::config::McpConfig::from_plugin_value(&val);
        if let Ok(res) =
            serde_json::from_value::<impromptu_mcp::protocol::McpCallToolResult>(val)
        {
            let _ = impromptu_mcp::guard::format_tool_result(&res, max_b.max(64));
        }
    }
}

/// `impromptu_media`: bounded gzip/deflate decoding, RSS/Atom/timedtext XML, HTML strip, & URLs.
pub fn fuzz_media(data: &[u8]) {
    if data.len() > MAX_INPUT_BYTES {
        return;
    }
    let text = String::from_utf8_lossy(data);
    let max_b = (take_u64(data) as usize) % 4_096;
    for enc in [
        None,
        Some(""),
        Some("gzip"),
        Some("deflate"),
        Some("identity"),
        Some("br"),
    ] {
        if let Ok(out) = impromptu_media::http::decode_bounded_encoding(
            data,
            enc,
            max_b,
            "https://example.com/feed",
        ) {
            assert!(out.len() <= max_b, "decoded payload exceeded max_bytes");
        }
    }
    let _ = impromptu_media::http::parse_retry_after_secs(&text);
    let _ = impromptu_media::fetcher::parse_rss_or_atom_feed(&text);
    let _ = impromptu_media::fetcher::parse_timedtext_xml(&text);
    let _ = impromptu_media::fetcher::extract_yt_caption_tracks(&text);
    let _ = impromptu_media::fetcher::extract_html_title(&text);
    let _ = impromptu_media::fetcher::strip_html_to_text(&text);
    let _ = impromptu_media::fetcher::resolve_youtube_feed_url(&text);
    let _ = impromptu_media::fetcher::is_trusted_youtube_caption_url(&text, false);
    let _ = impromptu_media::distill::parse_distillation_json(&text);
    let _ = impromptu_media::distill::sanitize_inline_title(&text);
    let _ = impromptu_media::distill::sanitize_untrusted_markdown(&text);
    let _ = impromptu_media::config::sanitize_slug("feed", &text);
    let _ = impromptu_media::config::parse_repo_slug(&text);
}

/// `impromptu_net`: `SafeNet` SSRF target/IP/event policy and net RPC contract validation.
pub fn fuzz_net(data: &[u8]) {
    if data.len() > MAX_INPUT_BYTES {
        return;
    }
    let text = String::from_utf8_lossy(data);
    let safe = impromptu_net::SafeNet::default();
    let _ = safe.check_target(&text);
    let _ = safe.check_ip(take_ip(data));
    let _ = impromptu_net::contract::contract_method_spec(&text);
    if let Ok(val) = serde_json::from_slice::<Value>(data) {
        if let Ok(custom) = impromptu_net::SafeNet::from_config_value(Some(&val)) {
            let _ = custom.check_target(&text);
        }
        let _ = safe.check_event(impromptu_net::EVENT_NET_REQUEST_BEFORE, &val);
        if let Ok(cfg) =
            serde_json::from_value::<impromptu_net::contract::NetPluginConfig>(val.clone())
        {
            let _ = cfg.validate();
        }
        if let Ok(p) =
            serde_json::from_value::<impromptu_net::contract::NetEmitParams>(val.clone())
        {
            let _ = p.validate();
        }
        if let Ok(p) =
            serde_json::from_value::<impromptu_net::contract::NetServeParams>(val.clone())
        {
            let _ = p.validate();
        }
        if let Ok(p) = serde_json::from_value::<impromptu_net::contract::NetProbeParams>(val) {
            let _ = p.validate();
        }
    }
}

/// `impromptu_permissions` (`packages/permissions/`): shell permission classifier, strict
/// `PermissionRulesDoc` decoding, `SandboxProfile` / Seatbelt SBPL rendering, and pure
/// `PermissionsProtocol::on` fail-closed sender invariants.
pub fn fuzz_permissions(data: &[u8]) {
    use impromptu_core::protocol::{Event, Protocol};
    use impromptu_core::state::is_human_principal;
    use impromptu_permissions::policy::{
        is_known_shell_tool_name, is_provably_read_only_shell_command,
        is_workspace_scoped_non_destructive_shell_command, PermissionRulesDoc,
    };
    use impromptu_permissions::protocol::{
        PermissionsProtocol, EVENT_DECISION_ANSWERED, EVENT_PERMISSION_REQUESTED,
        EVENT_PERMISSION_RULE_REVOKED, TOPIC_DECISIONS,
    };
    use impromptu_permissions::sandbox::{render_seatbelt_profile, SandboxProfile};

    if data.len() > MAX_INPUT_BYTES {
        return;
    }
    let text = String::from_utf8_lossy(data);
    let (raw_a, raw_b) = split_two(data);
    let a = String::from_utf8_lossy(raw_a);
    let b = String::from_utf8_lossy(raw_b);

    let _ = is_known_shell_tool_name(&text);
    let ro = is_provably_read_only_shell_command(&text);
    let ws = SCRATCH_DIR.with(|dir| dir.path().join("nonexistent-ws"));
    let ws_ok = is_workspace_scoped_non_destructive_shell_command(&text, None, &ws);
    if ro {
        assert!(!text.is_empty() && text.len() <= 4096);
        assert!(ws_ok, "read-only command must also be workspace-scoped");
    }

    if let Ok(sbpl) = render_seatbelt_profile(&SandboxProfile::ReadOnly {
        allowed_read_roots: vec![Path::new(&*a).to_path_buf()],
        allow_network: false,
    }) {
        assert!(!sbpl.contains('\0'));
        assert!(sbpl.contains("(deny default)"));
        assert!(sbpl.contains("(deny network*)"));
    }

    if let Ok(val) = serde_json::from_slice::<Value>(data) {
        if let Ok(doc) = PermissionRulesDoc::from_value(&val) {
            let re = serde_json::to_value(&doc).expect("serialize validated rules doc");
            assert_eq!(PermissionRulesDoc::from_value(&re).ok(), Some(doc));
        }
        if let Ok(profile) = serde_json::from_value::<SandboxProfile>(val.clone()) {
            if !profile.is_restricted() {
                assert!(render_seatbelt_profile(&profile).is_err());
            } else if let Ok(sbpl) = render_seatbelt_profile(&profile) {
                assert!(!sbpl.contains('\0'));
                assert!(sbpl.contains("(deny default)"));
            }
        }
        let proto = PermissionsProtocol::default();
        for kind in [
            EVENT_PERMISSION_REQUESTED,
            EVENT_DECISION_ANSWERED,
            EVENT_PERMISSION_RULE_REVOKED,
            &*b,
        ] {
            for sender in [None, Some("agent:worker"), Some("human:owner"), Some(&*a)] {
                let actions = proto.on(&Event {
                    topic: TOPIC_DECISIONS.to_string(),
                    kind: kind.to_string(),
                    seq: 1,
                    sender: sender.map(str::to_string),
                    payload: val.clone(),
                });
                if matches!(kind, EVENT_DECISION_ANSWERED | EVENT_PERMISSION_RULE_REVOKED)
                    && !sender.is_some_and(|s| is_human_principal(s.trim()))
                {
                    assert!(
                        actions.is_empty(),
                        "non-human sender must never emit actions for {kind}"
                    );
                }
            }
        }
    }
}

/// `impromptu_postgres_store`: DSN/URL parsing, SQL identifier quoting, expand-only DDL, & NOTIFY.
pub fn fuzz_postgres_store(data: &[u8]) {
    if data.len() > MAX_INPUT_BYTES {
        return;
    }
    let text = String::from_utf8_lossy(data);
    let (a, b) = split_two(data);
    let sa = String::from_utf8_lossy(a);
    let sb = String::from_utf8_lossy(b);
    let _ = impromptu_postgres_store::config::PostgresConfig::parse(&text);
    let _ = impromptu_postgres_store::config::SslMode::parse(&text);
    let _ = impromptu_postgres_store::config::ChannelBindingMode::parse(&text);
    let _ = impromptu_postgres_store::config::validate_scope(&text);
    let _ = impromptu_postgres_store::config::validate_secret_env_var_name("pw", &text);
    let _ = impromptu_postgres_store::config::is_postgres_url(&text);
    let _ = impromptu_postgres_store::schema::validate_pg_schema(&text);
    let _ = impromptu_postgres_store::schema::validate_dynamic_table_name(&text);
    if let Ok(q) = impromptu_postgres_store::schema::quote_ident("col", &text) {
        assert!(!q.contains('\0'));
    }
    let _ = impromptu_postgres_store::schema::qualify_table(&sa, &sb);
    let _ = impromptu_postgres_store::schema::validate_expand_only_statement(&text);
    let _ = impromptu_postgres_store::schema::advisory_lock_key(&[&sa, &sb]);
    let _ = impromptu_postgres_store::listen::NotifyPayload::decode(&text);
    let _ = impromptu_postgres_store::listen::NotifyPayload::encode(&sa, take_u64(b));
}

/// `impromptu_services`: blob/image dimension probing & thumbnails, TOML settings, secrets, RBAC.
pub fn fuzz_services(data: &[u8]) {
    if data.len() > MAX_INPUT_BYTES {
        return;
    }
    let text = String::from_utf8_lossy(data);
    let (a, b) = split_two(data);
    let sa = String::from_utf8_lossy(a);
    let sb = String::from_utf8_lossy(b);

    let _ = impromptu_services::blobs::validate_blob_id(&text);
    let _ = impromptu_services::blobs::validate_blob_rel_path(&sa, &sb);
    let fname = impromptu_services::blobs::sanitize_filename(Some(&text));
    assert!(!fname.contains('/') && !fname.contains('\\') && !fname.contains('\0'));
    let mime = impromptu_services::blobs::normalize_mime(Some(&text));
    let _ = impromptu_services::blobs::is_safe_inline_image(&mime);
    let _ = impromptu_services::blobs::parse_thumbnail_request(Some(&sa), Some(&sb));
    for img_mime in ["image/png", "image/jpeg", "image/gif", "image/webp"] {
        let _ = impromptu_services::blobs::probe_raster_dimensions(img_mime, data);
    }
    if data.len() <= 16_384 {
        let _ = impromptu_services::blobs::generate_thumbnail(
            "image/png",
            data,
            impromptu_services::blobs::ThumbnailTier::W320,
        );
    }
    let _ = impromptu_services::settings_patch::parse_user_config_toml(&text);
    let _ = impromptu_services::secrets::validate_secret_key(&text);
    let _ = impromptu_services::secrets::validate_provider_home_name(&text);
    let _ = impromptu_services::secrets::validate_sealed_freshness(take_i64(a), take_i64(b));
    let _ = impromptu_services::blocks::parse_ui_blocks_toml(
        "fuzz",
        &text,
        impromptu_services::blocks::TrustRing::Ring2,
    );
    if let Ok(val) = serde_json::from_slice::<Value>(data) {
        let _ = impromptu_services::rbac::Rbac::from_config_value(&val);
    }
}

/// `impromptu_shell`: `SafeShell` command checks, kill guard, credential paths, net grants, policy.
pub fn fuzz_shell(data: &[u8]) {
    if data.len() > MAX_INPUT_BYTES {
        return;
    }
    let text = String::from_utf8_lossy(data);
    let (a, b) = split_two(data);
    let sa = String::from_utf8_lossy(a);
    let sb = String::from_utf8_lossy(b);

    let safe = impromptu_shell::policy::SafeShell::default();
    let _ = safe.check_command(&text);
    let _ = impromptu_shell::shell_guard::guard_kill_command(&text, &[1, 42, 9999]);
    let _ = impromptu_shell::path_guard::strip_home_prefix(&text);
    SCRATCH_DIR.with(|dir| {
        let root = dir.path().join("nonexistent-root");
        let _ = impromptu_shell::path_guard::check_credential_path(
            &text,
            Path::new(text.as_ref()),
            Some(&root),
        );
    });
    let _ = impromptu_shell::net_access::normalize_net_grant_target(&text);
    let _ = impromptu_shell::net_access::net_grant_covers_target(&sa, &sb);
    let _ = impromptu_shell::net_access::net_deny_matches_target(&sa, &sb);
    let _ = impromptu_shell::scope_policy::ShellScopePolicy::from_json_str(&text);
    if let Ok(val) = serde_json::from_slice::<Value>(data) {
        let _ = impromptu_shell::contract::ShellPluginConfig::from_plugin_value(&val);
    }
}

/// `impromptu_skills`: YAML frontmatter `SKILL.md` parser, confined relative paths, channel keys.
pub fn fuzz_skills(data: &[u8]) {
    if data.len() > MAX_INPUT_BYTES {
        return;
    }
    let text = String::from_utf8_lossy(data);
    let _ = impromptu_skills::markdown::parse_skill_markdown("fuzz/SKILL.md", &text);
    let _ = impromptu_skills::contract::normalize_channel_key(&text);
    for req_md in [false, true] {
        if let Ok(rel) =
            impromptu_skills::contract::validate_confined_relative_path("fuzz", &text, req_md)
        {
            assert!(
                !has_parent_or_root(&rel),
                "confined skill path escaped: {rel:?}"
            );
        }
    }
    let _ = impromptu_skills::contract::validate_channel_prompt_files("fuzz", &[text.into_owned()]);
}

/// `impromptu_slack`: Markdown->mrkdwn, chunking, HMAC webhook signature verification, URLs/config.
pub fn fuzz_slack(data: &[u8]) {
    if data.len() > MAX_INPUT_BYTES {
        return;
    }
    let text = String::from_utf8_lossy(data);
    let (a, b) = split_two(data);
    let sa = String::from_utf8_lossy(a);
    let sb = String::from_utf8_lossy(b);

    let _ = impromptu_slack::mrkdwn::escape_mrkdwn(&text);
    let rendered = impromptu_slack::mrkdwn::markdown_to_mrkdwn(&text);
    let max_chars = (take_u64(data) as usize) % 128;
    let chunks = impromptu_slack::mrkdwn::chunk_mrkdwn(&rendered, max_chars);
    let limit = max_chars.max(1);
    for ch in &chunks {
        assert!(
            ch.chars().count() <= limit,
            "chunk_mrkdwn exceeded limit {limit}: {}",
            ch.chars().count()
        );
    }
    assert!(
        impromptu_slack::webhook::verify_slack_signature("", Some(&sa), Some(&sb), data, 1_700_000_000)
            .is_err(),
        "empty Slack signing secret must fail closed"
    );
    let _ = impromptu_slack::webhook::verify_slack_signature(
        "fuzz-signing-secret",
        Some(&sa),
        Some(&sb),
        data,
        take_i64(data),
    );
    let _ = impromptu_slack::events::strip_bot_mention(&sa, &sb);
    let _ = impromptu_slack::events::derive_thread_title(&text);
    let _ = impromptu_slack::config::is_valid_slack_id(&text);
    let _ = impromptu_slack::config::validate_api_base(&text);
    let _ = impromptu_slack::config::validate_ws_url(&text);
    if let Ok(val) = serde_json::from_slice::<Value>(data) {
        let _ = impromptu_slack::config::SlackConfig::from_value(&val);
    }
}

/// `impromptu_speech2text`: audio MIME/payload validation, endpoint URLs, CORS, bind addr, config.
pub fn fuzz_speech2text(data: &[u8]) {
    if data.len() > MAX_INPUT_BYTES {
        return;
    }
    let text = String::from_utf8_lossy(data);
    let (a, b) = split_two(data);
    let sa = String::from_utf8_lossy(a);

    let _ = impromptu_speech2text::validate_endpoint_url(&text);
    let _ = impromptu_speech2text::normalize_audio_mime(Some(&text));
    let _ = impromptu_speech2text::AudioPayload::validate(Some(&sa), b.to_vec());
    if let Ok(seg) = impromptu_speech2text::validate_model_segment(&text) {
        assert!(!seg.contains('/') && !seg.contains(".."));
    }
    let norm = impromptu_speech2text::normalize_transcript(&text);
    assert!(norm.chars().count() <= impromptu_speech2text::MAX_TRANSCRIPT_CHARS);
    let _ = impromptu_speech2text::server::validate_env_var_name("key", &text);
    let _ = impromptu_speech2text::server::validate_cors_origin(&text);
    // Keep `validate_bind_addr` strictly zero-network: only pass inputs that do not fall through
    // to OS DNS resolution (`to_socket_addrs`) for arbitrary non-localhost hostnames.
    let trimmed = text.trim();
    let avoids_dns = trimmed.parse::<std::net::SocketAddr>().is_ok()
        || match trimmed.rsplit_once(':') {
            None => true,
            Some((host, port)) => {
                port.parse::<u16>().is_err()
                    || host
                        .trim_start_matches('[')
                        .trim_end_matches(']')
                        .eq_ignore_ascii_case("localhost")
            }
        };
    if avoids_dns {
        if let Ok(addr) = impromptu_speech2text::server::validate_bind_addr(&text, false) {
            assert!(addr.ip().is_loopback(), "non-remote bind must stay loopback");
        }
    }
    let sock_str = std::net::SocketAddr::new(take_ip(a), take_u64(b) as u16).to_string();
    if let Ok(addr) = impromptu_speech2text::server::validate_bind_addr(&sock_str, false) {
        assert!(addr.ip().is_loopback(), "non-remote bind must stay loopback");
    }
    if let Ok(val) = serde_json::from_slice::<Value>(data) {
        let _ = impromptu_speech2text::extract_gemini_transcript(&val);
        let _ = impromptu_speech2text::Speech2TextConfig::from_json_value(&val);
        let _ = impromptu_speech2text::Speech2TextConfig::from_root_json(&val);
    }
}

/// `impromptu_store`: wake & delegated-tag token verification, store overrides, identifiers, globs.
pub fn fuzz_store(data: &[u8]) {
    if data.len() > MAX_INPUT_BYTES {
        return;
    }
    let text = String::from_utf8_lossy(data);
    let (a, b) = split_two(data);
    let sa = String::from_utf8_lossy(a);
    let sb = String::from_utf8_lossy(b);

    let _ = impromptu_store::adapter::parse_store_override(&text);
    let _ = impromptu_store::store::validate_identifier("id", &text);
    let _ = impromptu_store::validate_lock_globs("lock-1", &[text.to_string()]);
    assert!(
        impromptu_store::backend::verify_wake_token(
            &FIXED_SECRET,
            Some(&sa),
            &sb,
            &text,
            take_i64(data),
        )
        .is_err(),
        "unauthenticated wake token must fail closed"
    );
    assert!(
        impromptu_store::verify_delegated_tag_token(&FIXED_SECRET, Some(&sa), &sb, &text).is_err(),
        "unauthenticated delegated tag token must fail closed"
    );
    let _ = impromptu_store::sqlite_util::sqlite_read_pool_size(take_u64(data) as usize);
    if let Ok(val) = serde_json::from_slice::<Value>(data) {
        let _ = impromptu_store::adapter::parse_stores_value(val);
    }
}

/// `impromptu_store_http`: capability tokens, SSE IDs, ETags, CIDRs, OIDC/CORS/push URLs, codes.
pub fn fuzz_store_http(data: &[u8]) {
    if data.len() > MAX_INPUT_BYTES {
        return;
    }
    let text = String::from_utf8_lossy(data);
    let _ = impromptu_store_http::digest_bearer_token(&text);
    assert!(
        impromptu_store_http::verify_capability_token(
            &FIXED_SECRET,
            &text,
            "ui",
            Some("store-1"),
            take_i64(data),
        )
        .is_err(),
        "unauthenticated capability token must fail closed"
    );
    let _ = impromptu_store_http::parse_last_event_id(&text);
    let _ = impromptu_store_http::parse_weak_etag(&text);
    let _ = impromptu_store_http::normalize_base_path(&text);
    let _ = impromptu_store_http::validate_cors_origin(&text);
    let _ = impromptu_store_http::validate_http_base_url(&text);
    let _ = impromptu_store_http::validate_oidc_http_url(&text, false);
    let _ = impromptu_store_http::validate_oidc_redirect_uri(&text, false);
    let _ = impromptu_store_http::validate_relay_url(&text);
    let _ = impromptu_store_http::validate_vapid_subject(&text);
    let _ = impromptu_store_http::validate_webpush_endpoint(&text);
    let _ = impromptu_store_http::validate_funnel_allow_path(&text);
    let _ = impromptu_store_http::normalize_crockford_short_code(&text);
    let _ = impromptu_store_http::redact_scope_tokens_in_text(&text);
    if let Ok(cidr) = impromptu_store_http::IpCidr::from_str(&text) {
        let _ = cidr.contains(take_ip(data));
    }
}

/// `impromptu_swarm`: Markdown-masked mention extraction, frontmatter, path-lock globs, & policy.
pub fn fuzz_swarm(data: &[u8]) {
    if data.len() > MAX_INPUT_BYTES {
        return;
    }
    let text = String::from_utf8_lossy(data);
    let (a, b) = split_two(data);
    let sa = String::from_utf8_lossy(a);
    let sb = String::from_utf8_lossy(b);

    let body = serde_json::from_slice::<Value>(data).unwrap_or(Value::Null);
    let _ = impromptu_swarm::extract_mentions_and_roles(&text, &body);
    let _ = impromptu_swarm::agent_bundle::strip_yaml_frontmatter(&text);
    let _ = impromptu_swarm::agent_bundle::validate_tool_policy_table(&body, "fuzz");
    let _ = impromptu_swarm::path_locks::patterns_overlap(&sa, &sb);
    let score = impromptu_swarm::dedup::tag_similarity_score(&sa, &sb);
    assert!(!score.is_nan(), "tag_similarity_score must not return NaN");
    let _ = impromptu_swarm::conversation::validate_source_view(&text);
    let _ = impromptu_swarm::fast_track::normalize_change_id(&text);
    let _ = impromptu_swarm::fast_track::validate_snapshot_hash(&text);
    let _ = impromptu_swarm::chat_digest::validate_people_only_to_value(&body);
    let _ = impromptu_swarm::chat_digest::watermark_pk(&sa, &sb);
}

/// `impromptu_tape`: JSONL tape log decoding, branch-scoped keys, compaction checkpoints, & config.
pub fn fuzz_tape(data: &[u8]) {
    if data.len() > MAX_INPUT_BYTES {
        return;
    }
    let (a, b) = split_two(data);
    let sa = String::from_utf8_lossy(a);
    let sb = String::from_utf8_lossy(b);
    let _ = impromptu_tape::branch_state::TapeBranchScope::parse_scoped_key(&sa, &sb);
    if let Ok(val) = serde_json::from_slice::<Value>(data) {
        let _ = impromptu_tape::stdio_plugin::TapeHelloConfig::from_plugin_value(&val);
        let _ = impromptu_tape::context_deltas::parse_compaction_checkpoint_from_done_payload(
            &val, None,
        );
    }
    SCRATCH_DIR.with(|dir| {
        let tape_path = dir.path().join("fuzz.tape.jsonl");
        if fs::write(&tape_path, data).is_ok() {
            if let Ok(log) = impromptu_tape::read_tape_log(&tape_path) {
                let _ = impromptu_tape::export_tape_to_script_json(&log, Some(&sa));
                let _ = impromptu_tape::export_tape_to_script_json(&log, None);
                let _ = impromptu_tape::trace(&tape_path);
            }
        }
    });
}

/// `impromptu_ui`: `ui://` URIs, ViewSpec JSON compiler, CSS minifier, ESM specifiers, & URL safety.
pub fn fuzz_ui(data: &[u8]) {
    if data.len() > MAX_INPUT_BYTES {
        return;
    }
    let text = String::from_utf8_lossy(data);
    let (a, b) = split_two(data);
    let sa = String::from_utf8_lossy(a);
    let sb = String::from_utf8_lossy(b);

    let _ = impromptu_ui::parse_ui_uri(&text);
    let _ = impromptu_ui::view_compiler::compile_view_spec_json(
        &text,
        impromptu_ui::view_compiler::MountMode::Widget,
        true,
    );
    let _ = impromptu_ui::view_compiler::sanitize_node_id(&text, "node");
    let _ = impromptu_ui::view_compiler::sanitize_doc_id(&text, "doc");
    let _ = impromptu_ui::view_compiler::normalize_tone(&text);
    if impromptu_ui::view_compiler::is_safe_url(&text) {
        assert!(
            !text.trim().to_ascii_lowercase().starts_with("javascript:"),
            "javascript: URL must never be marked safe"
        );
    }
    let _ = impromptu_ui::view_compiler::compute_metric_pct(take_f64(a), take_f64(b));
    let _ = impromptu_ui::asset_pack::css_chunk_is_bundle_safe(data);
    let _ = impromptu_ui::asset_pack::minify_css_bundle("fuzz.css", &[("a.css", data)]);
    let _ = impromptu_ui::asset_pack::build_importmap_json(&sa, &sb);
    let _ = impromptu_ui::esm_bundle::resolve_ui_specifier(&sa, &sb);
    let _ = impromptu_ui::esm_bundle::is_ui_esm_chunk_path(&text);
    let _ = impromptu_ui::logo::HexColor::parse(&text);
    let _ = impromptu_ui::logo::LogoAsset::from_path(&text);
}

/// `impromptu_ui_manifest`: UI block TOML, page declarations, shortcut chords/`when` AST, & slugs.
pub fn fuzz_ui_manifest(data: &[u8]) {
    if data.len() > MAX_INPUT_BYTES {
        return;
    }
    let text = String::from_utf8_lossy(data);
    let _ = impromptu_ui_manifest::blocks::parse_ui_blocks_toml(
        "fuzz",
        &text,
        impromptu_ui_manifest::blocks::TrustRing::Ring2,
    );
    let _ = impromptu_ui_manifest::blocks::is_valid_block_kind(&text);
    let _ = impromptu_ui_manifest::blocks::is_valid_block_rel_path(&text);
    let _ = impromptu_ui_manifest::blocks::is_valid_resource_uri(&text);
    let _ = impromptu_ui_manifest::blocks::is_valid_ui_capability(&text);
    let _ = impromptu_ui_manifest::arch_pages::is_valid_page_id(&text);
    if let Ok(p) = impromptu_ui_manifest::arch_pages::validate_frame_entry_path(&text, "entry") {
        assert!(!has_parent_or_root(&p), "frame entry path escaped: {p:?}");
    }
    let _ = impromptu_ui_manifest::arch_pages::validate_aux_spec_ref_path(&text, "spec");
    let _ = impromptu_ui_manifest::shortcuts::parse_canonical_chord(&text);
    let _ = impromptu_ui_manifest::shortcuts::parse_when(&text);
    let _ = impromptu_ui_manifest::views_validate::validate_slug(&text);
    let _ = impromptu_ui_manifest::views_validate::parse_param_type(&text);
    if let Ok(val) = serde_json::from_slice::<Value>(data) {
        let pages = match val {
            Value::Array(items) => items,
            other => vec![other],
        };
        let _ = impromptu_ui_manifest::arch_pages::parse_plugin_pages_checked("fuzz", pages);
    }
}
