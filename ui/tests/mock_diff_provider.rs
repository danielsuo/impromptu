//! Hermetic OOP `core::rpc` v1 mock plugin for `ui/tests/diff_api_test.rs`.
//!
//! Supports:
//! - Default mode: `diff_provider = 1` + `review_provider = 1` (configurable `--id`, `--scheme`,
//!   `--name`, `--delay-ms`, `--no-review`).
//! - `--mode=workspace`: minimal `workspace_list` / `workspace_diff` tool server reading
//!   `--workspaces-json=<path>` for testing `ws:<id>` delegation.

use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use impromptu_core::plugin::{ConfigReloadParams, ConfigReloadResult};
use impromptu_core::rpc::{RpcError, RpcErrorCode};
use impromptu_core::{Func, Input, Output};
use impromptu_turn::plugin::PluginBuilder;
use impromptu_turn::{DoorClass, FuncToolExt};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

#[derive(Clone)]
struct MockCfg {
    name: &'static str,
    id: String,
    scheme: String,
    delay_ms: u64,
    mode: String,
    workspaces_json: Option<PathBuf>,
}

fn parse_args() -> MockCfg {
    let mut name = "mockrev".to_string();
    let mut id = "mockrev".to_string();
    let mut scheme = "review:mockrev".to_string();
    let mut delay_ms = 0u64;
    let mut mode = "provider".to_string();
    let mut workspaces_json = None;
    for arg in std::env::args().skip(1) {
        if let Some(v) = arg.strip_prefix("--name=") {
            name = v.to_string();
        } else if let Some(v) = arg.strip_prefix("--id=") {
            id = v.to_string();
        } else if let Some(v) = arg.strip_prefix("--scheme=") {
            scheme = v.to_string();
        } else if let Some(v) = arg.strip_prefix("--delay-ms=") {
            delay_ms = v.parse().unwrap_or(0);
        } else if let Some(v) = arg.strip_prefix("--mode=") {
            mode = v.to_string();
        } else if let Some(v) = arg.strip_prefix("--workspaces-json=") {
            workspaces_json = Some(PathBuf::from(v));
        }
    }
    MockCfg {
        name: Box::leak(name.into_boxed_str()),
        id,
        scheme,
        delay_ms,
        mode,
        workspaces_json,
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn change_key(provider: &str, change_ref: &str) -> String {
    format!("{provider}:{}", &sha256_hex(change_ref.as_bytes())[..32])
}

fn snap_hash(provider: &str, change_ref: &str, rev: &str) -> String {
    sha256_hex(format!("{provider}:{change_ref}:{rev}").as_bytes())
}

fn diff_caps() -> Value {
    json!({
        "context": true,
        "blame": true,
        "interdiff": true,
        "rebased_3way": true,
        "blobs": true,
        "stack": false,
        "staged_index": false,
        "local_snapshots": true,
        "worktrees": false,
        "patch_bundles": false,
        "ignore_whitespace": true,
        "writable_workspace": false,
    })
}

fn review_caps() -> Value {
    json!({
        "list_changes": true,
        "incremental_sync": true,
        "background_source": false,
        "remote_drafts": false,
        "publish_comments": false,
        "publish_replies": false,
        "quick_ack_done": false,
        "remote_resolve": false,
        "votes": false,
        "labels": true,
        "requirements": true,
        "attention_set": false,
        "manage_reviewers": false,
        "analyzer_findings": true,
        "suggested_fixes": false,
        "checks": true,
        "atomic_publish": false,
        "multi_line_anchors": true,
        "file_anchors": true,
        "change_anchors": true,
        "external_links": true,
    })
}

fn build_snapshot(cfg: &MockCfg, change_ref: &str, rev_id: &str, interdiff: Option<Value>) -> Value {
    let ordinal: u32 = rev_id.trim_start_matches('s').parse().unwrap_or(1);
    let h1 = snap_hash(&cfg.id, change_ref, "s1");
    let h_cur = if let Some(ref idf) = interdiff {
        let from = idf["from_rev"].as_str().unwrap_or("s1");
        snap_hash(&cfg.id, change_ref, &format!("{from}..{rev_id}"))
    } else {
        snap_hash(&cfg.id, change_ref, rev_id)
    };
    let mut files = vec![json!({
        "path": "src/lib.rs",
        "status": "modified",
        "category": "source",
        "added": 2,
        "deleted": 1,
        "hunk_ids": ["h:0123456789abcdef"],
        "file_hash": sha256_hex(b"src/lib.rs"),
        "size_bytes": 120,
        "is_file_only": false,
    })];
    if interdiff.is_none() {
        files.push(json!({
            "path": "tests/lib_test.rs",
            "status": "added",
            "category": "test",
            "added": 4,
            "deleted": 0,
            "hunk_ids": ["h:fedcba9876543210"],
            "file_hash": sha256_hex(b"tests/lib_test.rs"),
            "size_bytes": 80,
            "is_file_only": false,
        }));
        files.push(json!({
            "path": "assets/icon.svg",
            "status": "added",
            "category": "image",
            "added": 0,
            "deleted": 0,
            "hunk_ids": [],
            "file_hash": sha256_hex(b"assets/icon.svg"),
            "size_bytes": 48,
            "is_file_only": true,
        }));
    }
    let (hunks, file_only, added) = if interdiff.is_some() { (1, 0, 2) } else { (2, 1, 6) };
    json!({
        "schema_version": 1,
        "change_ref": change_ref,
        "change_key": change_key(&cfg.id, change_ref),
        "provider": cfg.id,
        "title": format!("Mock change from {}", cfg.id),
        "description": "Exercise /api/diff/* OOP relay.",
        "state": "pending",
        "mutable": true,
        "rev": {
            "rev_id": rev_id,
            "ordinal": ordinal,
            "snapshot_hash": h_cur,
            "base_rev": "base1",
            "parent_revs": [],
            "author": "alice",
            "timestamp_ms": 1_700_000_000_000i64,
        },
        "revisions": [
            {
                "rev_id": "s1",
                "ordinal": 1,
                "snapshot_hash": h1,
                "base_rev": "base0",
                "parent_revs": [],
            },
            {
                "rev_id": rev_id,
                "ordinal": ordinal,
                "snapshot_hash": h_cur,
                "base_rev": "base1",
                "parent_revs": [],
            }
        ],
        "interdiff": interdiff,
        "stats": {
            "files": files.len(),
            "added": added,
            "deleted": 1,
            "generated_lines": 0,
            "orphan_dist_only": false,
            "hunks": hunks,
            "file_only": file_only,
        },
        "files": files,
        "media": [],
        "caps": diff_caps(),
        "external_url": "https://example.invalid/review/42",
    })
}

fn build_workspace_plugin(cfg: MockCfg) -> PluginBuilder {
    let ws_path = cfg.workspaces_json.clone();
    let list_tool = Func::tool_typed(
        "workspace_list",
        "List mock workspaces.",
        move |_req: Value, _inp: Input| {
            let ws_path = ws_path.clone();
            async move {
                let raw = match ws_path {
                    Some(p) => std::fs::read_to_string(p).map_err(|e| e.to_string())?,
                    None => r#"{"workspaces":[]}"#.to_string(),
                };
                let val: Value = serde_json::from_str(&raw).map_err(|e| e.to_string())?;
                Ok(Output { value: val, ..Default::default() })
            }
        },
    )
    .with_door(DoorClass::Read);

    let diff_tool = Func::tool_typed(
        "workspace_diff",
        "Return mock unified diff for a tempdir workspace.",
        move |req: Value, _inp: Input| async move {
            let id = req.get("id").and_then(Value::as_str).unwrap_or("ws");
            let patch = "diff --git a/hello.txt b/hello.txt\n--- a/hello.txt\n+++ b/hello.txt\n@@ -1 +1 @@\n-old\n+new\n";
            Ok(Output {
                value: json!({
                    "id": id,
                    "dirty": true,
                    "changed_files": ["hello.txt"],
                    "patch": patch,
                    "truncated": false,
                }),
                ..Default::default()
            })
        },
    )
    .with_door(DoorClass::Read);

    PluginBuilder::new("workspace")
        .version("0.1.0")
        .tool_funcs(vec![list_tool, diff_tool])
}

fn build_provider_plugin(cfg: MockCfg) -> PluginBuilder {
    let cfg = Arc::new(cfg);
    let c = || Arc::clone(&cfg);

    let (cd, cr, ci, cf, cc, cb, cbl, ccap, crd, crl, crs) =
        (c(), c(), c(), c(), c(), c(), c(), c(), c(), c(), c());
    let head_revs = Arc::new(std::sync::Mutex::new(std::collections::HashMap::<String, u32>::new()));
    let (hr_res, hr_cap) = (Arc::clone(&head_revs), Arc::clone(&head_revs));

    PluginBuilder::new(cfg.name)
        .version("0.1.0")
        .on_config_reload(|_params: ConfigReloadParams| async move {
            Ok(ConfigReloadResult { ok: true, ..Default::default() })
        })
        .rpc_method("diff_provider/describe", move |_req: Value| {
            let cfg = Arc::clone(&cd);
            async move {
                Ok(json!({
                    "id": cfg.id,
                    "schemes": [cfg.scheme],
                    "display_name": format!("Mock {}", cfg.id),
                    "schema_version": 1,
                    "caps": diff_caps(),
                }))
            }
        })
        .rpc_method("diff_provider/resolve", move |req: Value| {
            let cfg = Arc::clone(&cr);
            let heads = Arc::clone(&hr_res);
            async move {
                if cfg.delay_ms > 0 {
                    tokio::time::sleep(Duration::from_millis(cfg.delay_ms)).await;
                }
                let cref = req["change_ref"].as_str().ok_or_else(|| {
                    RpcError::new(RpcErrorCode::InvalidParams, "missing change_ref")
                })?;
                let default_rev = {
                    let ord = heads.lock().unwrap().get(cref).copied().unwrap_or(2);
                    format!("s{ord}")
                };
                let rev = req.get("rev").and_then(Value::as_str).unwrap_or(&default_rev);
                Ok(build_snapshot(&cfg, cref, rev, None))
            }
        })
        .rpc_method("diff_provider/interdiff", move |req: Value| {
            let cfg = Arc::clone(&ci);
            async move {
                let cref = req["change_ref"].as_str().ok_or_else(|| {
                    RpcError::new(RpcErrorCode::InvalidParams, "missing change_ref")
                })?;
                let from_rev = req["from_rev"].as_str().ok_or_else(|| {
                    RpcError::new(RpcErrorCode::InvalidParams, "missing from_rev")
                })?;
                let to_rev = req["to_rev"].as_str().ok_or_else(|| {
                    RpcError::new(RpcErrorCode::InvalidParams, "missing to_rev")
                })?;
                let meta = json!({
                    "from_rev": from_rev,
                    "to_rev": to_rev,
                    "kind": "rebased_3way",
                    "base_moved": true,
                    "from_snapshot_hash": snap_hash(&cfg.id, cref, from_rev),
                    "to_snapshot_hash": snap_hash(&cfg.id, cref, to_rev),
                });
                Ok(build_snapshot(&cfg, cref, to_rev, Some(meta)))
            }
        })
        .rpc_method("diff_provider/file_diff", move |req: Value| {
            let _cfg = Arc::clone(&cf);
            async move {
                let cref = req["change_ref"].as_str().unwrap_or("");
                let sh = req["snapshot_hash"].as_str().unwrap_or("");
                let path = req["path"].as_str().unwrap_or("");
                if path == "assets/icon.svg" {
                    return Ok(json!({
                        "schema_version": 1,
                        "change_ref": cref,
                        "snapshot_hash": sh,
                        "file": {
                            "path": path,
                            "status": "added",
                            "category": "image",
                            "added": 0,
                            "deleted": 0,
                            "hunk_ids": [],
                            "file_hash": sha256_hex(b"assets/icon.svg"),
                            "size_bytes": 48,
                            "is_file_only": true,
                        },
                        "hunks": [],
                        "has_more": false,
                        "binary": {
                            "mime_type": "image/svg+xml",
                            "new_size_bytes": 48,
                            "safe_inline_image": true,
                        }
                    }));
                }
                Ok(json!({
                    "schema_version": 1,
                    "change_ref": cref,
                    "snapshot_hash": sh,
                    "file": {
                        "path": path,
                        "status": "modified",
                        "category": "source",
                        "added": 2,
                        "deleted": 1,
                        "hunk_ids": ["h:0123456789abcdef"],
                        "file_hash": sha256_hex(path.as_bytes()),
                        "size_bytes": 120,
                        "is_file_only": false,
                    },
                    "hunks": [{
                        "hunk_id": "h:0123456789abcdef",
                        "old_start": 1,
                        "old_count": 1,
                        "new_start": 1,
                        "new_count": 2,
                        "content_hash": sha256_hex(b"h1"),
                        "context_before_hash": "",
                        "context_after_hash": "",
                        "changed_lines": 3,
                        "whitespace_only": false,
                        "lines": [
                            { "kind": "del", "old_line": 1, "text": "let x = 1;", "spans": [{ "start": 8, "end": 9 }], "truncated": false },
                            { "kind": "add", "new_line": 1, "text": "let x = 2;", "spans": [{ "start": 8, "end": 9 }], "truncated": false },
                            { "kind": "add", "new_line": 2, "text": "let y = x;", "spans": [], "truncated": false }
                        ]
                    }],
                    "has_more": false,
                    "language": "rust",
                }))
            }
        })
        .rpc_method("diff_provider/context", move |req: Value| {
            let _cfg = Arc::clone(&cc);
            async move {
                let side = req["side"].as_str().unwrap_or("");
                if !matches!(side, "old" | "new") {
                    return Err(RpcError::new(RpcErrorCode::InvalidParams, "expected old|new"));
                }
                Ok(json!({
                    "schema_version": 1,
                    "change_ref": req["change_ref"],
                    "snapshot_hash": req["snapshot_hash"],
                    "path": req["path"],
                    "side": side,
                    "start": req["start"],
                    "end": req["end"],
                    "lines": [{ "line": 1, "text": "let x = 2;", "truncated": false }],
                    "has_more": false,
                }))
            }
        })
        .rpc_method("diff_provider/blame", move |req: Value| {
            let _cfg = Arc::clone(&cb);
            async move {
                Ok(json!([{
                    "start": req["start"],
                    "end": req["end"],
                    "commit": "abc1234",
                    "author": "alice",
                    "author_time_ms": 1_700_000_000_000i64,
                    "summary": "init",
                }]))
            }
        })
        .rpc_method("diff_provider/blob", move |req: Value| {
            let _cfg = Arc::clone(&cbl);
            async move {
                let path = req["path"].as_str().unwrap_or("");
                let side = req["side"].as_str().unwrap_or("new");
                match path {
                    "assets/icon.svg" => {
                        let bytes = b"<svg xmlns=\"http://www.w3.org/2000/svg\"><script>alert(1)</script></svg>";
                        Ok(json!({
                            "schema_version": 1,
                            "path": path,
                            "side": side,
                            "mime_type": "image/svg+xml",
                            "size_bytes": bytes.len(),
                            "sha256": sha256_hex(bytes),
                            "safe_inline_image": true,
                            "is_binary": false,
                            "oversized": false,
                            "data_base64": B64.encode(bytes),
                        }))
                    }
                    "assets/pixel.png" => {
                        let bytes = b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR";
                        Ok(json!({
                            "schema_version": 1,
                            "path": path,
                            "side": side,
                            "mime_type": "image/png",
                            "size_bytes": bytes.len(),
                            "sha256": sha256_hex(bytes),
                            "safe_inline_image": true,
                            "is_binary": true,
                            "oversized": false,
                            "data_base64": B64.encode(bytes),
                        }))
                    }
                    "assets/huge.bin" => {
                        let bytes = vec![0u8; 2 * 1024 * 1024 + 1];
                        Ok(json!({
                            "schema_version": 1,
                            "path": path,
                            "side": side,
                            "mime_type": "application/octet-stream",
                            "size_bytes": bytes.len(),
                            "sha256": sha256_hex(&bytes),
                            "safe_inline_image": false,
                            "is_binary": true,
                            "oversized": false,
                            "data_base64": B64.encode(&bytes),
                        }))
                    }
                    "assets/huge_meta.bin" => Ok(json!({
                        "schema_version": 1,
                        "path": path,
                        "side": side,
                        "mime_type": "image/png",
                        "size_bytes": 3 * 1024 * 1024,
                        "safe_inline_image": true,
                        "is_binary": true,
                        "oversized": true,
                    })),
                    _ => Err(RpcError::new(RpcErrorCode::NotFound, "blob not found")),
                }
            }
        })
        .rpc_method("diff_provider/snapshot_capture", move |req: Value| {
            let cfg = Arc::clone(&ccap);
            let heads = Arc::clone(&hr_cap);
            async move {
                let cref = req["change_ref"].as_str().unwrap_or("");
                let ord = {
                    let mut g = heads.lock().unwrap();
                    let next = g.get(cref).copied().unwrap_or(2) + 1;
                    g.insert(cref.to_string(), next);
                    next
                };
                let rev_id = format!("s{ord}");
                Ok(json!({
                    "rev_id": rev_id,
                    "ordinal": ord,
                    "snapshot_hash": snap_hash(&cfg.id, cref, &rev_id),
                    "base_rev": "base1",
                    "parent_revs": [],
                    "label": req.get("label").cloned().unwrap_or(Value::Null),
                }))
            }
        })
        .rpc_method("review_provider/describe", move |_req: Value| {
            let cfg = Arc::clone(&crd);
            async move {
                Ok(json!({
                    "id": cfg.id,
                    "schemes": [cfg.scheme],
                    "display_name": format!("Mock Review {}", cfg.id),
                    "schema_version": 1,
                    "caps": review_caps(),
                }))
            }
        })
        .rpc_method("review_provider/list_changes", move |_req: Value| {
            let cfg = Arc::clone(&crl);
            async move {
                let cref = format!("{}:42", cfg.scheme);
                Ok(json!({
                    "schema_version": 1,
                    "provider": cfg.id,
                    "items": [{
                        "change_ref": cref,
                        "change_key": change_key(&cfg.id, &cref),
                        "provider": cfg.id,
                        "title": "Remote mock change",
                        "state": "pending",
                        "mutable": true,
                        "viewer_relation": "incoming",
                        "latest_rev": "s2",
                        "snapshot_hash": snap_hash(&cfg.id, &cref, "s2"),
                        "in_attention": true,
                        "unresolved_count": 1,
                        "updated_at_ms": 1_700_000_000_000i64,
                    }],
                    "has_more": false,
                }))
            }
        })
        .rpc_method("review_provider/sync", move |req: Value| {
            let cfg = Arc::clone(&crs);
            async move {
                let cref = req["change_ref"].as_str().ok_or_else(|| {
                    RpcError::new(RpcErrorCode::InvalidParams, "missing change_ref")
                })?;
                let prev_cursor = req.get("cursor").and_then(Value::as_str).unwrap_or("");
                let next_cursor = if prev_cursor == "cur-1" { "cur-2" } else { "cur-1" };
                let sh = snap_hash(&cfg.id, cref, "s2");
                Ok(json!({
                    "schema_version": 1,
                    "review": {
                        "schema_version": 1,
                        "change_ref": cref,
                        "provider": cfg.id,
                        "state": "pending",
                        "viewer_relation": "authored",
                        "latest_rev": "s2",
                        "participants": [],
                        "requirements": [],
                        "checks": [],
                        "attention_set": [],
                        "unresolved_count": 1,
                        "external_url": "https://example.invalid/review/42",
                        "caps": review_caps(),
                    },
                    "upserts": [{
                        "external_id": "ext-c1",
                        "external_thread_id": "ext-t1",
                        "anchor": {
                            "kind": "hunk",
                            "path": "src/lib.rs",
                            "hunk_id": "h:0123456789abcdef",
                            "rev_id": "s2",
                            "snapshot_hash": sh,
                        },
                        "body": "Please double-check overflow handling here.",
                        "kind": "action",
                        "author": {
                            "id": "bob",
                            "display_name": "Bob",
                            "kind": "human",
                            "is_self": false,
                            "trusted": false,
                        },
                        "remote_resolved": false,
                        "publish_state": "published",
                    }],
                    "deleted_ids": [],
                    "await_targets": ["human:owner"],
                    "next_cursor": next_cursor,
                    "etag": format!("etag-{next_cursor}"),
                    "has_more": false,
                }))
            }
        })
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let cfg = parse_args();
    let builder = if cfg.mode == "workspace" {
        build_workspace_plugin(cfg)
    } else {
        build_provider_plugin(cfg)
    };
    if let Err(err) = builder.serve_stdio().await {
        eprintln!("[mock-diff-provider] {err}");
        std::process::exit(1);
    }
}
