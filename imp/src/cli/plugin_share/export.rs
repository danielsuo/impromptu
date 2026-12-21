//! Bundle staging and export (`imp plugin share`).

use super::super::plugin::{
    derive_capabilities, plugins_data_dir, resolve_test_plugin_spec, target_config_path,
};
use super::super::plugin_archive::{
    copy_verified_dir_no_symlinks, stage_write_file, validate_bundle_rel_path,
    write_tar_gz_from_stage, MAX_BUNDLE_FILE_BYTES,
};
use super::super::plugin_git::TempStageGuard;
use super::{
    sha256_hex, BundleFileEntry, BundleKind, BundleManifest, BundlePluginMeta, BundleSessionMeta,
    BUNDLE_MANIFEST_FILE, BUNDLE_SCHEMA_VERSION,
};
use impromptu_core::config::{resolve_path, try_load_config, write_file_atomic};
use impromptu_core::redact::{redact_json, redact_secrets};
use impromptu_core::stack::canonical_root_check;
use impromptu_core::plugin::{validate_plugin_name, PluginManifest};
use impromptu_store::{epoch_now_ms, open_store_path, NodeQuery, Store, StoreConfig};
use impromptu_swarm::{
    dependency_edges_for, dependent_edges_for, query_conversation, ConversationQuery,
};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

pub struct ShareBundleOpts<'a> {
    pub target: Option<&'a str>,
    pub out: Option<&'a Path>,
    pub session: Option<&'a str>,
    pub store: Option<&'a Path>,
    pub config_snippet: bool,
    pub cfg: Option<&'a Path>,
    pub json: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ShareAssetKind {
    Skill,
    Layout,
    Theme,
    Widget,
}

#[derive(Default)]
struct ShareStageAcc {
    staged: BTreeMap<String, (Vec<u8>, bool)>,
    kinds: Vec<BundleKind>,
    bundle_name: Option<String>,
    bundle_version: String,
    description: String,
    plugin_meta: Option<BundlePluginMeta>,
    session_meta: Option<BundleSessionMeta>,
    config_snippet_included: bool,
}

fn is_skip_entry_name(name: &str) -> bool {
    matches!(name, ".git" | "target" | "node_modules" | ".DS_Store" | "__pycache__")
}

fn classify_rel_file_kind(rel: &str) -> &'static str {
    if rel.starts_with("plugin/") {
        if rel.contains("/skills/") || rel.ends_with("/SKILL.md") {
            "skill"
        } else if rel.ends_with(".tmux") {
            "layout"
        } else if rel.ends_with(".css") {
            "theme"
        } else if rel.contains("/widgets/") || rel.contains("/panes/") {
            "widget"
        } else {
            "plugin"
        }
    } else if rel.starts_with("skills/") {
        "skill"
    } else if rel.starts_with("layouts/") || rel.ends_with(".tmux") {
        "layout"
    } else if rel.starts_with("themes/") || rel.ends_with(".css") {
        "theme"
    } else if rel.starts_with("widgets/") {
        "widget"
    } else if rel.starts_with("session/") {
        "session"
    } else if rel.starts_with("config/") {
        "config"
    } else {
        "asset"
    }
}

fn copy_tree_into_stage(
    src_root: &Path,
    stage_root: &Path,
    dest_prefix: &str,
    entries: &mut BTreeMap<String, (Vec<u8>, bool)>,
) -> Result<(), String> {
    let canon_root = std::fs::canonicalize(src_root)
        .map_err(|e| format!("failed to canonicalize {}: {e}", src_root.display()))?;
    let mut stack = vec![canon_root.clone()];
    while let Some(dir) = stack.pop() {
        let rd = std::fs::read_dir(&dir)
            .map_err(|e| format!("failed to read {}: {e}", dir.display()))?;
        let mut children: Vec<PathBuf> = rd.flatten().map(|e| e.path()).collect();
        children.sort();
        for child in children {
            let fname = child.file_name().and_then(|s| s.to_str()).unwrap_or("");
            if is_skip_entry_name(fname) {
                continue;
            }
            let meta = std::fs::symlink_metadata(&child)
                .map_err(|e| format!("failed to stat {}: {e}", child.display()))?;
            if meta.file_type().is_symlink() {
                canonical_root_check(&child, &canon_root)?;
                continue;
            }
            if meta.is_dir() {
                stack.push(child);
                continue;
            }
            if !meta.is_file() {
                continue;
            }
            let rel_under_src = child
                .strip_prefix(&canon_root)
                .map_err(|e| format!("strip_prefix failed: {e}"))?;
            let rel_str = format!(
                "{}/{}",
                dest_prefix.trim_end_matches('/'),
                rel_under_src.to_string_lossy().replace('\\', "/")
            );
            let rel = validate_bundle_rel_path(&rel_str)?;
            if rel == BUNDLE_MANIFEST_FILE {
                continue;
            }
            let data = std::fs::read(&child)
                .map_err(|e| format!("failed to read {}: {e}", child.display()))?;
            if data.len() as u64 > MAX_BUNDLE_FILE_BYTES {
                return Err(format!("file '{}' exceeds max bundle file size (32 MiB)", rel));
            }
            #[cfg(unix)]
            let executable = {
                use std::os::unix::fs::PermissionsExt;
                meta.permissions().mode() & 0o111 != 0
            };
            #[cfg(not(unix))]
            let executable = false;
            stage_write_file(stage_root, &rel, &data, executable)?;
            entries.insert(rel, (data, executable));
        }
    }
    Ok(())
}

fn sanitize_toml_value(val: &mut toml::Value, sensitive_key: bool) {
    match val {
        toml::Value::String(s) => {
            if sensitive_key {
                if !s.trim().is_empty() {
                    *s = "[REDACTED]".to_string();
                }
            } else {
                *s = redact_secrets(s);
            }
        }
        toml::Value::Array(arr) => {
            for item in arr {
                sanitize_toml_value(item, sensitive_key);
            }
        }
        toml::Value::Table(tbl) => {
            for (k, v) in tbl.iter_mut() {
                let kl = k.to_ascii_lowercase().replace('-', "_");
                let is_sens = sensitive_key
                    || kl == "env"
                    || kl.contains("secret")
                    || kl.contains("token")
                    || kl.contains("password")
                    || kl.contains("passwd")
                    || kl.contains("api_key")
                    || kl.contains("apikey")
                    || kl.contains("private_key")
                    || kl.contains("credential")
                    || kl.contains("cookie")
                    || kl.contains("bearer")
                    || kl == "auth"
                    || kl == "authorization";
                sanitize_toml_value(v, is_sens);
            }
        }
        _ => {}
    }
}

fn build_sanitized_config_snippet(cfg_path: &Path) -> Result<Vec<u8>, String> {
    let raw = std::fs::read_to_string(cfg_path)
        .map_err(|e| format!("failed to read config {}: {e}", cfg_path.display()))?;
    let mut val: toml::Value =
        toml::from_str(&raw).map_err(|e| format!("invalid TOML in {}: {e}", cfg_path.display()))?;
    sanitize_toml_value(&mut val, false);
    let rendered =
        toml::to_string_pretty(&val).map_err(|e| format!("failed to render config snippet: {e}"))?;
    Ok(rendered.into_bytes())
}

fn resolve_store_for_share(
    explicit_store: Option<&Path>,
    cfg_path: &Path,
) -> Result<PathBuf, String> {
    if let Some(p) = explicit_store {
        return Ok(p.to_path_buf());
    }
    if cfg_path.is_file() {
        let sc = StoreConfig::load_from_path(Some(cfg_path))?;
        if let Some(p) = sc.path.as_deref().and_then(resolve_path) {
            return Ok(p);
        }
    }
    Err("exporting a session requires `--store <db>` or `[store].path` in config.toml".into())
}

fn build_session_export(
    store: &Store,
    session_id: &str,
) -> Result<(Vec<u8>, BundleSessionMeta), String> {
    let mut messages = query_conversation(
        store,
        ConversationQuery { thread_id: Some(session_id.into()), limit: Some(500), ..Default::default() },
    )
    .map_err(|e| format!("failed to query session '{session_id}': {e}"))?;
    if messages.is_empty() {
        messages = query_conversation(
            store,
            ConversationQuery { node_id: Some(session_id.into()), limit: Some(500), ..Default::default() },
        )
        .map_err(|e| format!("failed to query session '{session_id}': {e}"))?;
    }

    let mut nodes_by_id = BTreeMap::new();
    if let Some(root) = store.node_get(session_id)? {
        nodes_by_id.insert(root.id.clone(), root);
    }
    for m in &messages {
        if let Some(n) = store.node_get(&m.id)? {
            nodes_by_id.insert(n.id.clone(), n);
        }
    }
    for n in store.node_query(NodeQuery {
        tags: vec!["artifact".into()],
        limit: Some(200),
        ..Default::default()
    })? {
        if n.id == session_id
            || n.owner == session_id
            || n.body["session_id"].as_str() == Some(session_id)
            || n.body["thread_id"].as_str() == Some(session_id)
        {
            nodes_by_id.insert(n.id.clone(), n);
        }
    }
    if messages.is_empty() && nodes_by_id.is_empty() {
        return Err(format!("session '{session_id}' not found in Store"));
    }

    let mut edges = Vec::new();
    for nid in nodes_by_id.keys() {
        for (dst, kind) in dependency_edges_for(store, nid)? {
            edges.push(json!({"src": nid, "dst": dst, "kind": kind}));
        }
        for (src, kind) in dependent_edges_for(store, nid)? {
            edges.push(json!({"src": src, "dst": nid, "kind": kind}));
        }
    }
    let mut seen_edges = BTreeSet::new();
    edges.retain(|e| {
        seen_edges.insert((
            e["src"].as_str().unwrap_or("").to_string(),
            e["dst"].as_str().unwrap_or("").to_string(),
            e["kind"].as_str().unwrap_or("").to_string(),
        ))
    });

    let red_messages: Vec<Value> = messages
        .iter()
        .map(|m| redact_json(&serde_json::to_value(m).unwrap_or(Value::Null)))
        .collect();
    let red_nodes: Vec<Value> = nodes_by_id
        .values()
        .map(|n| redact_json(&serde_json::to_value(n).unwrap_or(Value::Null)))
        .collect();
    let red_edges: Vec<Value> = edges
        .iter()
        .map(|e| redact_json(&serde_json::to_value(e).unwrap_or(Value::Null)))
        .collect();

    let meta = BundleSessionMeta {
        session_id: session_id.to_string(),
        message_count: red_messages.len(),
        node_count: red_nodes.len(),
        edge_count: red_edges.len(),
    };
    let payload = json!({
        "schema_version": 1,
        "session_id": session_id,
        "messages": red_messages,
        "nodes": red_nodes,
        "edges": red_edges,
    });
    let bytes = serde_json::to_vec_pretty(&payload).map_err(|e| e.to_string())?;
    Ok((bytes, meta))
}

fn detect_share_asset(raw: &str) -> Result<(PathBuf, ShareAssetKind), String> {
    let p = resolve_path(raw)
        .ok_or_else(|| format!("share target '{raw}' not found as a plugin or file path"))?;
    if !p.exists() {
        return Err(format!("share target '{}' does not exist", p.display()));
    }
    if p.is_dir() {
        if p.join("SKILL.md").is_file() {
            return Ok((p, ShareAssetKind::Skill));
        }
        if p.join("pane.json").is_file() || p.join("pane.toml").is_file() || p.join("widget.json").is_file() {
            return Ok((p, ShareAssetKind::Widget));
        }
        return Err(format!(
            "directory '{}' is not a plugin (plugin.toml), skill (SKILL.md), or widget",
            p.display()
        ));
    }
    let fname = p.file_name().and_then(|s| s.to_str()).unwrap_or("");
    if fname == "SKILL.md" {
        return Ok((p, ShareAssetKind::Skill));
    }
    match p.extension().and_then(|s| s.to_str()) {
        Some("tmux") => Ok((p, ShareAssetKind::Layout)),
        Some("css") => Ok((p, ShareAssetKind::Theme)),
        Some("js" | "html" | "json" | "jsonc" | "toml") => Ok((p, ShareAssetKind::Widget)),
        _ => Err(format!(
            "unsupported share target '{}' (expected plugin, skill, .tmux, .css, or widget)",
            p.display()
        )),
    }
}

fn stage_single_file_asset(
    stage_dir: &Path,
    src_path: &Path,
    rel: String,
    staged: &mut BTreeMap<String, (Vec<u8>, bool)>,
) -> Result<(), String> {
    let data = std::fs::read(src_path)
        .map_err(|e| format!("failed to read {}: {e}", src_path.display()))?;
    stage_write_file(stage_dir, &rel, &data, false)?;
    staged.insert(rel, (data, false));
    Ok(())
}

fn stage_non_plugin_asset(
    stage_dir: &Path,
    raw_target: &str,
    acc: &mut ShareStageAcc,
) -> Result<(), String> {
    let (asset_path, asset_kind) = detect_share_asset(raw_target)?;
    match asset_kind {
        ShareAssetKind::Skill => {
            if asset_path.is_dir() {
                let sname = asset_path.file_name().and_then(|s| s.to_str()).unwrap_or("skill");
                let clean = validate_plugin_name(sname)?;
                acc.bundle_name = Some(clean.clone());
                copy_tree_into_stage(&asset_path, stage_dir, &format!("skills/{clean}"), &mut acc.staged)?;
            } else {
                let sname = asset_path
                    .parent()
                    .and_then(|p| p.file_name())
                    .and_then(|s| s.to_str())
                    .filter(|s| !s.is_empty())
                    .unwrap_or("skill");
                let clean = validate_plugin_name(sname)?;
                acc.bundle_name = Some(clean.clone());
                stage_single_file_asset(stage_dir, &asset_path, format!("skills/{clean}/SKILL.md"), &mut acc.staged)?;
            }
            acc.kinds.push(BundleKind::Skill);
        }
        ShareAssetKind::Layout => {
            let fname = asset_path.file_name().and_then(|s| s.to_str()).ok_or("invalid layout filename")?;
            let stem = asset_path.file_stem().and_then(|s| s.to_str()).unwrap_or("layout");
            acc.bundle_name = Some(validate_plugin_name(stem)?);
            stage_single_file_asset(stage_dir, &asset_path, format!("layouts/{fname}"), &mut acc.staged)?;
            acc.kinds.push(BundleKind::Layout);
        }
        ShareAssetKind::Theme => {
            let fname = asset_path.file_name().and_then(|s| s.to_str()).ok_or("invalid theme filename")?;
            let stem = asset_path.file_stem().and_then(|s| s.to_str()).unwrap_or("theme");
            acc.bundle_name = Some(validate_plugin_name(stem)?);
            stage_single_file_asset(stage_dir, &asset_path, format!("themes/{fname}"), &mut acc.staged)?;
            acc.kinds.push(BundleKind::Theme);
        }
        ShareAssetKind::Widget => {
            let stem = asset_path.file_stem().and_then(|s| s.to_str()).unwrap_or("widget");
            let clean = validate_plugin_name(stem)?;
            acc.bundle_name = Some(clean.clone());
            if asset_path.is_dir() {
                copy_tree_into_stage(&asset_path, stage_dir, &format!("widgets/{clean}"), &mut acc.staged)?;
            } else {
                let fname = asset_path.file_name().and_then(|s| s.to_str()).ok_or("invalid widget filename")?;
                stage_single_file_asset(
                    stage_dir,
                    &asset_path,
                    format!("widgets/{clean}/{fname}"),
                    &mut acc.staged,
                )?;
            }
            acc.kinds.push(BundleKind::Widget);
        }
    }
    Ok(())
}

fn stage_target_entry(
    stage_dir: &Path,
    raw_target: &str,
    cfg: Option<&Path>,
    acc: &mut ShareStageAcc,
) -> Result<(), String> {
    let looks_like_plugin_manifest = resolve_path(raw_target).is_some_and(|p| {
        p.file_name().and_then(|s| s.to_str()) == Some("plugin.toml")
            || (p.is_dir() && p.join("plugin.toml").is_file())
    });
    let plugin_spec = match resolve_test_plugin_spec(raw_target, cfg) {
        Ok(spec) => Some(spec),
        Err(e) if looks_like_plugin_manifest => return Err(e),
        Err(_) => None,
    };
    if let Some(spec) = plugin_spec {
        let manifest: PluginManifest = try_load_config(&spec.root_dir.join("plugin.toml"))?;
        let caps = derive_capabilities(&spec, &manifest);
        acc.bundle_name = Some(spec.name.clone());
        acc.bundle_version = spec.version.clone().unwrap_or_else(|| "0.1.0".into());
        acc.description = format!("Impromptu plugin bundle for {}", spec.name);
        acc.plugin_meta = Some(BundlePluginMeta {
            name: spec.name.clone(),
            version: acc.bundle_version.clone(),
            capabilities: caps.allow,
            has_cmd: !spec.cmd.is_empty(),
        });
        copy_tree_into_stage(&spec.root_dir, stage_dir, "plugin", &mut acc.staged)?;
        acc.kinds.push(BundleKind::Plugin);
        return Ok(());
    }
    stage_non_plugin_asset(stage_dir, raw_target, acc)
}

fn write_bundle_output(
    stage_dir: &Path,
    manifest: &BundleManifest,
    out_opt: Option<&Path>,
    as_json: bool,
) -> Result<(), String> {
    let default_out = PathBuf::from(format!("{}-bundle.tar.gz", manifest.name));
    let out_path = out_opt.unwrap_or(&default_out);
    let out_str = out_path.to_string_lossy();
    let is_archive = out_str.ends_with(".tar.gz") || out_str.ends_with(".tgz");

    if is_archive {
        write_tar_gz_from_stage(stage_dir, manifest, out_path)?;
    } else {
        if out_path.exists() || std::fs::symlink_metadata(out_path).is_ok() {
            return Err(format!("output bundle directory '{}' already exists", out_path.display()));
        }
        copy_verified_dir_no_symlinks(stage_dir, out_path)?;
    }

    if as_json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "ok": true,
                "out": out_path.display().to_string(),
                "format": if is_archive { "tar.gz" } else { "dir" },
                "manifest": manifest,
            }))
            .map_err(|e| e.to_string())?
        );
    } else {
        println!(
            "Shared {} bundle '{}' ({} files) -> {}",
            manifest.kind.as_str(),
            manifest.name,
            manifest.files.len(),
            out_path.display()
        );
    }
    Ok(())
}

pub fn cmd_share(opts: ShareBundleOpts<'_>) -> Result<(), String> {
    if opts.target.is_none() && opts.session.is_none() && !opts.config_snippet {
        return Err(
            "provide a <target> (plugin, skill, .tmux, .css, widget), --session <id>, or --config-snippet"
                .into(),
        );
    }
    let cfg_path = target_config_path(opts.cfg);
    let stage = TempStageGuard::new(&plugins_data_dir(), "share-stage")?;
    std::fs::create_dir_all(&stage.path)
        .map_err(|e| format!("failed to create staging dir: {e}"))?;

    let mut acc = ShareStageAcc { bundle_version: "0.1.0".to_string(), ..Default::default() };
    if let Some(raw_target) = opts.target {
        stage_target_entry(&stage.path, raw_target, opts.cfg, &mut acc)?;
    }
    if let Some(sid) = opts.session {
        let store_path = resolve_store_for_share(opts.store, &cfg_path)?;
        let store = open_store_path(&store_path)?;
        let (bytes, smeta) = build_session_export(&store, sid)?;
        let rel = "session/session.json".to_string();
        stage_write_file(&stage.path, &rel, &bytes, false)?;
        acc.staged.insert(rel, (bytes, false));
        acc.session_meta = Some(smeta);
        if acc.bundle_name.is_none() {
            let safe: String = sid
                .chars()
                .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '-' })
                .collect();
            acc.bundle_name = Some(validate_plugin_name(&safe)?);
        }
        acc.kinds.push(BundleKind::Session);
    }
    if opts.config_snippet {
        let bytes = build_sanitized_config_snippet(&cfg_path)?;
        let rel = "config/snippet.toml".to_string();
        stage_write_file(&stage.path, &rel, &bytes, false)?;
        acc.staged.insert(rel, (bytes, false));
        acc.config_snippet_included = true;
        if acc.bundle_name.is_none() {
            acc.bundle_name = Some("shared-config".into());
        }
        acc.kinds.push(BundleKind::Config);
    }

    let final_name = acc.bundle_name.ok_or("failed to determine bundle name")?;
    let final_kind = if acc.kinds.len() == 1 { acc.kinds[0] } else { BundleKind::Mixed };
    let files: Vec<BundleFileEntry> = acc
        .staged
        .iter()
        .map(|(path, (data, executable))| BundleFileEntry {
            path: path.clone(),
            kind: classify_rel_file_kind(path).to_string(),
            sha256: sha256_hex(data),
            bytes: data.len() as u64,
            executable: *executable,
        })
        .collect();
    let manifest = BundleManifest {
        schema_version: BUNDLE_SCHEMA_VERSION,
        name: final_name,
        version: acc.bundle_version,
        kind: final_kind,
        description: acc.description,
        created_at_ms: epoch_now_ms(),
        plugin: acc.plugin_meta,
        session: acc.session_meta,
        config_snippet_included: acc.config_snippet_included,
        files,
    };
    let manifest_toml = toml::to_string_pretty(&manifest)
        .map_err(|e| format!("failed to render {BUNDLE_MANIFEST_FILE}: {e}"))?;
    write_file_atomic(&stage.path.join(BUNDLE_MANIFEST_FILE), manifest_toml.as_bytes())?;
    write_bundle_output(&stage.path, &manifest, opts.out, opts.json)
}
