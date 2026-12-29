use impromptu_core::state::StoreBackendExt;
use impromptu_core::{Context, Event, Input, Plugin};
use impromptu_knowledge::{
    CreateKnowledgeReq, DeleteKnowledgeReq, Knowledge, KnowledgeConfig, KnowledgeEngine,
    KnowledgeLinks, KnowledgeRecord, MemoryTurnState as State, ReadKnowledgeReq,
    SearchKnowledgeReq, UpdateKnowledgeReq, MAX_BODY_BYTES, MAX_DECISIONS_BUDGET_BYTES,
    MAX_DECISIONS_INJECTED, MAX_REVISIONS, MAX_SNIPPET_CHARS, STATE_INJECTED_DECISIONS,
};
use impromptu_store::{in_memory_store, Caller, CommitOp, Precondition, Store};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::sync::Arc;

fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn write_test_blob(store: &Store, bytes: &[u8]) -> String {
    let sha = sha256_hex(bytes);
    let path = format!("blobs/{sha}");
    store.file_write(&path, bytes, false).unwrap();
    let node_id = format!("blob:{sha}");
    store
        .commit_as(
            &Caller::new("tester"),
            &[Precondition::NodeVersion {
                id: node_id.clone(),
                expected: 0,
            }],
            &[CommitOp::PutNode {
                id: Some(node_id),
                tags: vec!["blob_ref".into()],
                owner: "tester".into(),
                body: json!({
                    "id": sha,
                    "path": path,
                    "mime_type": "text/markdown",
                    "filename": "note.md",
                    "size_bytes": bytes.len() as i64,
                    "created_ms": store.now_ms(),
                }),
            }],
        )
        .unwrap();
    sha
}

#[test]
fn knowledge_crud_versioning_retention_and_pagination() {
    let store = Arc::new(in_memory_store());
    let eng = KnowledgeEngine::new(store, KnowledgeConfig::default());

    let created = eng
        .create(CreateKnowledgeReq {
            kind: Some("doc".into()),
            title: "Architecture Overview".into(),
            summary: Some("Core event harness and plugin layout".into()),
            body: Some(json!("v1 body: 😀 alpha beta gamma delta epsilon")),
            tags: vec!["arch".into(), "CORE".into()],
            author: Some("worker1".into()),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(created.header.id, "kn-000001");
    assert_eq!(created.header.aux_ref, "aux://kn-000001");
    assert_eq!(created.header.version, 1);
    assert_eq!(created.header.scope, "board");
    assert_eq!(created.header.tags, vec!["arch", "core"]);

    // Update 25 times -> versions 2..=26; only last 20 revisions (7..=26) retained.
    for v in 2..=26u64 {
        let updated = eng
            .update(UpdateKnowledgeReq {
                id: format!("aux://{}", created.header.id),
                expected_version: Some(v - 1),
                body: Some(json!(format!("revision {v} content"))),
                summary: Some(format!("summary v{v}")),
                author: Some("worker2".into()),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(updated.header.version, v);
        assert!(updated.header.revisions.len() <= MAX_REVISIONS);
    }

    let latest = eng
        .read(ReadKnowledgeReq {
            id: created.header.id.clone(),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(latest.header.version, 26);
    assert_eq!(latest.requested_version, 26);
    assert_eq!(latest.body, "revision 26 content");
    assert_eq!(latest.header.revisions.len(), MAX_REVISIONS);
    assert_eq!(latest.header.revisions.first().unwrap().version, 7);
    assert_eq!(latest.header.revisions.last().unwrap().version, 26);

    // Oldest retained revision (v7) is readable; pruned v1 returns clear error.
    let v7 = eng
        .read(ReadKnowledgeReq {
            id: created.header.id.clone(),
            version: Some(7),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(v7.body, "revision 7 content");

    let pruned_err = eng
        .read(ReadKnowledgeReq {
            id: created.header.id.clone(),
            version: Some(1),
            ..Default::default()
        })
        .unwrap_err();
    assert!(pruned_err.contains("no longer retained"), "err={pruned_err}");

    // Stale CAS update fails cleanly without clobbering v26.
    let cas_err = eng
        .update(UpdateKnowledgeReq {
            id: created.header.id.clone(),
            expected_version: Some(25),
            body: Some(json!("stale write")),
            ..Default::default()
        })
        .unwrap_err();
    assert!(cas_err.contains("version conflict"), "err={cas_err}");

    // Multi-byte UTF-8 char pagination.
    let utf8_doc = eng
        .create(CreateKnowledgeReq {
            kind: Some("note".into()),
            title: "UTF-8 Paging".into(),
            summary: Some("Char slicing".into()),
            body: Some(json!("αβγδεζηθικ")),
            ..Default::default()
        })
        .unwrap();
    let p1 = eng
        .read(ReadKnowledgeReq {
            id: utf8_doc.header.id.clone(),
            offset_chars: Some(0),
            max_chars: Some(4),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(p1.body, "αβγδ");
    assert_eq!(p1.total_chars, 10);
    assert!(p1.has_more);
    assert_eq!(p1.next_offset_chars, Some(4));

    let p2 = eng
        .read(ReadKnowledgeReq {
            id: utf8_doc.header.id.clone(),
            offset_chars: p1.next_offset_chars,
            max_chars: Some(10),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(p2.body, "εζηθικ");
    assert!(!p2.has_more);
    assert_eq!(p2.next_offset_chars, None);

    // Same-owner 21 updates physically prune v1 node from Store.
    for v in 2..=22u64 {
        eng.update(UpdateKnowledgeReq {
            id: utf8_doc.header.id.clone(),
            body: Some(json!(format!("same-owner v{v}"))),
            ..Default::default()
        })
        .unwrap();
    }
    assert!(
        eng.store()
            .node_get(&format!("{}:v1", utf8_doc.header.id))
            .unwrap()
            .is_none_or(|n| n.deleted),
        "v1 revision node should be physically pruned for same owner"
    );
    assert!(
        eng.store()
            .node_get(&format!("{}:v3", utf8_doc.header.id))
            .unwrap()
            .is_some_and(|n| !n.deleted),
        "v3 revision node should be retained"
    );
}

#[test]
fn knowledge_blob_verification_and_limits() {
    let store = Arc::new(in_memory_store());
    let eng = KnowledgeEngine::new(store.clone(), KnowledgeConfig::default());

    let text = "# Report from blob\n\nVerified payload.\n";
    let sha = write_test_blob(&store, text.as_bytes());

    let rec = eng
        .create(CreateKnowledgeReq {
            kind: Some("report".into()),
            title: "Blob-backed Report".into(),
            summary: Some("Hydrated via body_from_blob".into()),
            body_from_blob: Some(sha.clone()),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(rec.body, text);
    assert_eq!(rec.header.blob_id.as_deref(), Some(sha.as_str()));
    assert!(rec.header.links.blobs.contains(&sha));

    // Mutually exclusive body + body_from_blob fails.
    let both_err = eng
        .create(CreateKnowledgeReq {
            kind: Some("doc".into()),
            title: "Both".into(),
            summary: Some("Bad".into()),
            body: Some(json!("inline")),
            body_from_blob: Some(sha.clone()),
            ..Default::default()
        })
        .unwrap_err();
    assert!(both_err.contains("mutually exclusive"), "err={both_err}");

    // Missing blob fails.
    let missing_sha = "0".repeat(64);
    let miss_err = eng
        .create(CreateKnowledgeReq {
            kind: Some("doc".into()),
            title: "Missing".into(),
            summary: Some("Bad".into()),
            body_from_blob: Some(missing_sha),
            ..Default::default()
        })
        .unwrap_err();
    assert!(miss_err.contains("not found"), "err={miss_err}");

    // Oversized body > 256 KiB fails.
    let huge = "x".repeat(MAX_BODY_BYTES + 1);
    let size_err = eng
        .create(CreateKnowledgeReq {
            kind: Some("doc".into()),
            title: "Huge".into(),
            summary: Some("Too big".into()),
            body: Some(json!(huge)),
            ..Default::default()
        })
        .unwrap_err();
    assert!(size_err.contains("exceeds"), "err={size_err}");

    // Non-UTF-8 blob fails cleanly.
    let bin_sha = write_test_blob(&store, &[0xff, 0xfe, 0x00, 0x80]);
    let utf8_err = eng
        .create(CreateKnowledgeReq {
            kind: Some("doc".into()),
            title: "Binary".into(),
            summary: Some("Not UTF-8".into()),
            body_from_blob: Some(bin_sha.clone()),
            ..Default::default()
        })
        .unwrap_err();
    assert!(utf8_err.contains("UTF-8"), "err={utf8_err}");

    // Binary artifact referencing blob_id + links works without loading binary as body,
    // and passing blob_id: Some("") clears blob_id on update.
    let art = eng
        .create(CreateKnowledgeReq {
            kind: Some("artifact".into()),
            title: "Binary Bundle".into(),
            summary: Some("External binary attachment".into()),
            blob_id: Some(bin_sha.clone()),
            links: Some(KnowledgeLinks {
                tasks: vec!["task-5603".into()],
                ..Default::default()
            }),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(art.header.blob_id.as_deref(), Some(bin_sha.as_str()));
    assert_eq!(art.header.links.tasks, vec!["task-5603"]);

    let cleared = eng
        .update(UpdateKnowledgeReq {
            id: art.header.id.clone(),
            blob_id: Some(String::new()),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(cleared.header.blob_id, None);
}

#[test]
fn knowledge_hybrid_fuzzy_search_snippets_and_incremental_sync() {
    let store = Arc::new(in_memory_store());
    let eng = KnowledgeEngine::new(store.clone(), KnowledgeConfig::default());

    let d1 = eng
        .create(CreateKnowledgeReq {
            kind: Some("runbook".into()),
            title: "Fuzzy Search Architecture".into(),
            summary: Some("BM25 and Damerau-Levenshtein ranking over Store artifacts".into()),
            body: Some(json!(format!(
                "{} fuzzy matching with character trigrams and bounded edit distance {}",
                "intro ".repeat(35),
                "tail ".repeat(35)
            ))),
            tags: vec!["search".into(), "fuzzy".into()],
            author: Some("alice".into()),
            ..Default::default()
        })
        .unwrap();

    let d2 = eng
        .create(CreateKnowledgeReq {
            kind: Some("report".into()),
            title: "SQLite Migration Benchmark".into(),
            summary: Some("Latency distribution across shards".into()),
            body: Some(json!(
                "Detailed benchmark mentioning architecture briefly at the end."
            )),
            tags: vec!["sqlite".into(), "perf".into()],
            author: Some("bob".into()),
            ..Default::default()
        })
        .unwrap();

    // 1. Typo query ("fuYzy serach") still hits d1 via DL + trigrams, and snippet <= 160 chars!
    let typo_res = eng
        .search(SearchKnowledgeReq {
            query: Some("fuYzy serach".into()),
            ..Default::default()
        })
        .unwrap();
    assert!(!typo_res.items.is_empty());
    assert_eq!(typo_res.items[0].id, d1.header.id);
    assert!(typo_res.items[0].snippet.contains("**"));
    assert!(
        typo_res.items[0].snippet.chars().count() <= MAX_SNIPPET_CHARS,
        "snippet len={}",
        typo_res.items[0].snippet.chars().count()
    );

    // 2. Prefix + field-weight ranking: "architecture" in title (d1) ranks above body mention (d2).
    let arch_res = eng
        .search(SearchKnowledgeReq {
            query: Some("architec".into()),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(arch_res.items.len(), 2);
    assert_eq!(arch_res.items[0].id, d1.header.id);
    assert_eq!(arch_res.items[1].id, d2.header.id);

    // 3. Multi-kind & tag & author filtering.
    let filt = eng
        .search(SearchKnowledgeReq {
            kind: Some("report,note".into()),
            tag: Some("sqlite".into()),
            author: Some("bob".into()),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(filt.total, 1);
    assert_eq!(filt.items[0].id, d2.header.id);

    // 4. Incremental sync: create via second engine sharing same Store, then update & delete!
    let writer2 = KnowledgeEngine::new(store.clone(), KnowledgeConfig::default());
    let d3 = writer2
        .create(CreateKnowledgeReq {
            kind: Some("doc".into()),
            title: "Incremental Sync Check".into(),
            summary: Some("Added by external writer".into()),
            body: Some(json!("quantum entanglement telemetry")),
            ..Default::default()
        })
        .unwrap();

    let sync_hit = eng
        .search(SearchKnowledgeReq {
            query: Some("entanglement".into()),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(sync_hit.total, 1);
    assert_eq!(sync_hit.items[0].id, d3.header.id);

    // Update d3 externally -> index picks up revision via events_since.
    writer2
        .update(UpdateKnowledgeReq {
            id: d3.header.id.clone(),
            body: Some(json!("supernova calibration baseline")),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(
        eng.search(SearchKnowledgeReq {
            query: Some("entanglement".into()),
            ..Default::default()
        })
        .unwrap()
        .total,
        0
    );
    assert_eq!(
        eng.search(SearchKnowledgeReq {
            query: Some("supernova".into()),
            ..Default::default()
        })
        .unwrap()
        .total,
        1
    );

    // Delete d3 -> removed from search index via NodeDeleted event.
    writer2
        .delete(DeleteKnowledgeReq {
            id: d3.header.id,
            ..Default::default()
        })
        .unwrap();
    assert_eq!(
        eng.search(SearchKnowledgeReq {
            query: Some("supernova".into()),
            ..Default::default()
        })
        .unwrap()
        .total,
        0
    );
}

#[test]
fn turn_start_injects_shared_decisions_once_with_budget_caps() {
    let store = Arc::new(in_memory_store());
    let eng = KnowledgeEngine::new(store.clone(), KnowledgeConfig::default());

    // Decision defaults to scope="shared".
    let dec1 = eng
        .create(CreateKnowledgeReq {
            kind: Some("decision".into()),
            title: "Use Rust-first tooling".into(),
            summary: Some("Always build swarm tooling in Rust unless justified.".into()),
            author: Some("lead".into()),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(dec1.header.scope, "shared");

    // Non-shared decision must NOT be injected.
    eng.create(CreateKnowledgeReq {
        kind: Some("decision".into()),
        title: "Private worker scratchpad".into(),
        summary: Some("Worker-only note".into()),
        scope: Some("worker1".into()),
        ..Default::default()
    })
    .unwrap();

    // Shared non-decision note must NOT be injected.
    eng.create(CreateKnowledgeReq {
        kind: Some("note".into()),
        title: "Shared note".into(),
        summary: Some("Just a note, not a decision".into()),
        scope: Some("shared".into()),
        ..Default::default()
    })
    .unwrap();

    let mut state = State::default();
    let patch1 = eng.turn_start_decisions_patch(&state).unwrap();
    let sys1 = patch1.append_system.clone().unwrap();
    assert!(sys1.contains("## Shared Swarm Decisions"));
    assert!(sys1.contains(&dec1.header.id));
    assert!(!sys1.contains("Worker-only note"));
    assert!(!sys1.contains("Just a note"));
    state.apply_patch(patch1);

    // Second turn with no changes -> empty patch (no duplicate injection).
    let patch2 = eng.turn_start_decisions_patch(&state).unwrap();
    assert!(patch2.append_system.is_none());

    // Updating dec1 to v2 emits a KV-safe user-message tail delta (never mutating `system_prompt`).
    eng.update(UpdateKnowledgeReq {
        id: dec1.header.id.clone(),
        summary: Some("Updated Rust-first rule.".into()),
        ..Default::default()
    })
    .unwrap();
    let patch3 = eng.turn_start_decisions_patch(&state).unwrap();
    assert!(
        patch3.append_system.is_none(),
        "Turn 2+ must not mutate append_system: {:?}",
        patch3.append_system
    );
    assert_eq!(patch3.append_messages.len(), 1);
    assert_eq!(patch3.append_messages[0].role, "user");
    let delta3 = &patch3.append_messages[0].content;
    assert!(
        delta3.contains(&format!("[{} v2]", dec1.header.id)),
        "delta3={delta3}"
    );
    state.apply_patch(patch3);
    assert_eq!(state.system_prompt, sys1);

    // Add 20 more long shared decisions -> verify count/char/byte budget caps.
    for i in 0..20 {
        eng.create(CreateKnowledgeReq {
            kind: Some("decision".into()),
            title: format!("Decision {i}"),
            summary: Some(format!("Rule {i}: {}", "z".repeat(450))),
            author: Some("lead".into()),
            ..Default::default()
        })
        .unwrap();
    }

    let fresh_state = State::default();
    let capped_patch = eng.turn_start_decisions_patch(&fresh_state).unwrap();
    let sys_capped = capped_patch.append_system.unwrap();
    assert!(sys_capped.len() <= MAX_DECISIONS_BUDGET_BYTES + 64);
    let injected_arr = capped_patch
        .plugin_state_patch
        .get(STATE_INJECTED_DECISIONS)
        .and_then(Value::as_array)
        .unwrap();
    assert!(injected_arr.len() <= MAX_DECISIONS_INJECTED);
}

#[tokio::test]
async fn inproc_plugin_registers_tools_and_executes_via_context() {
    let store = Arc::new(in_memory_store());
    let plugin = Knowledge::new(store, KnowledgeConfig::default());
    let mut ctx = Context::new();
    plugin.register(&mut ctx).unwrap();
    assert_eq!(plugin.name(), "knowledge");

    let names: Vec<String> = ctx.funcs.iter().map(|f| f.name.clone()).collect();
    for expected in [
        "knowledge_create",
        "knowledge_update",
        "knowledge_read",
        "knowledge_search",
    ] {
        assert!(names.contains(&expected.to_string()), "missing tool {expected}");
    }

    let create_fn = ctx.funcs.iter().find(|f| f.name == "knowledge_create").unwrap().clone();
    let out = create_fn
        .invoke(
            Input::new(
                "knowledge_create",
                Event::new(
                    "tool.call",
                    json!({
                        "kind": "doc",
                        "title": "Inproc Context Doc",
                        "summary": "Registered through Core Plugin trait",
                        "body": "Hello from inproc Context"
                    }),
                ),
                0,
            ),
            None,
        )
        .await
        .unwrap();
    let rec: KnowledgeRecord = serde_json::from_value(out.value).unwrap();
    assert_eq!(rec.header.id, "kn-000001");
    assert_eq!(rec.body, "Hello from inproc Context");
}

#[test]
fn custom_slug_id_formats_and_versions_meta_parity() {
    let store = Arc::new(in_memory_store());
    let eng = KnowledgeEngine::new(store.clone(), KnowledgeConfig::default());

    let custom = eng
        .create(CreateKnowledgeReq {
            id: Some("aux://custom-slug_01".into()),
            kind: Some("dataset".into()),
            title: "Custom Slug Dataset".into(),
            summary: Some("JSON format default for dataset".into()),
            body: Some(json!(r#"{"rows":42}"#)),
            author: Some("worker1".into()),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(custom.header.id, "custom-slug_01");
    assert_eq!(custom.header.aux_ref, "aux://custom-slug_01");
    assert_eq!(custom.header.format, "json");
    assert_eq!(custom.header.revisions[0].title, "Custom Slug Dataset");
    assert_eq!(
        custom.header.revisions[0].created_ms,
        custom.header.revisions[0].updated_ms
    );

    // Duplicate custom ID is rejected with conflict.
    let dup_err = eng
        .create(CreateKnowledgeReq {
            id: Some("custom-slug_01".into()),
            kind: Some("doc".into()),
            title: "Dup".into(),
            summary: Some("Dup".into()),
            body: Some(json!("dup")),
            ..Default::default()
        })
        .unwrap_err();
    assert!(dup_err.contains("already exists"), "err={dup_err}");

    // Text format + Plot default format + versions_meta / artifact_id on Store nodes.
    let plot = eng
        .create(CreateKnowledgeReq {
            kind: Some("plot".into()),
            title: "Latency".into(),
            summary: Some("Plot default format".into()),
            body: Some(json!({"type": "line", "values": [1, 2, 3]})),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(plot.header.format, "plot-json");
    assert!(plot.body.contains("\"type\": \"line\""));

    let text_doc = eng
        .create(CreateKnowledgeReq {
            kind: Some("note".into()),
            format: Some("text".into()),
            title: "Plain Note".into(),
            summary: Some("Text format".into()),
            body: Some(json!("plain text body")),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(text_doc.header.format, "text");

    // Omitted kind and summary default to kind="doc", summary="".
    let minimal = eng
        .create(CreateKnowledgeReq {
            title: "Minimal Doc".into(),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(minimal.header.kind, "doc");
    assert_eq!(minimal.header.summary, "");

    let node = store.node_get(&custom.header.id).unwrap().unwrap();
    assert!(node.body.get("versions_meta").is_some());
    let rev_node = store
        .node_get(&format!("{}:v1", custom.header.id))
        .unwrap()
        .unwrap();
    assert_eq!(rev_node.body["artifact_id"], "custom-slug_01");
    assert_eq!(rev_node.body["title"], "Custom Slug Dataset");
}

#[test]
fn untrusted_author_cannot_escalate_owner_or_attach_auth_tags() {
    let store = Arc::new(in_memory_store());
    let eng = KnowledgeEngine::new(store.clone(), KnowledgeConfig::default());

    let rec = eng
        .create(CreateKnowledgeReq {
            kind: Some("doc".into()),
            title: "Privilege Check".into(),
            tags: vec![
                "role:lead".into(),
                "approval:ok".into(),
                "risk:high".into(),
                "human".into(),
                "arch".into(),
            ],
            author: Some("human:admin".into()),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(rec.header.tags, vec!["arch"]);

    let node = store.node_get(&rec.header.id).unwrap().unwrap();
    assert_eq!(node.owner, Caller::default().principal);
    assert!(!node.tags.iter().any(|t| t == "role:lead" || t == "human" || t.starts_with("approval:") || t.starts_with("risk:")));

    // Reserved `store` principal is rejected outright.
    let store_err = eng
        .create(CreateKnowledgeReq {
            title: "Reserved Store Author".into(),
            author: Some("store".into()),
            ..Default::default()
        })
        .unwrap_err();
    assert!(store_err.contains("permission denied"), "err={store_err}");

    // Another engine using authenticated `agent:other` creates an item; `eng` (`agent:agent`)
    // passing `author: Some("human:admin")` still commits as `agent:agent` (cannot delete other owner's node
    // or escalate on delete).
    let other = KnowledgeEngine::with_caller(
        store.clone(),
        KnowledgeConfig::default(),
        Caller::agent("other").unwrap(),
    );
    let owned_by_other = other
        .create(CreateKnowledgeReq {
            title: "Other Owner Item".into(),
            ..Default::default()
        })
        .unwrap();
    let other_node = store.node_get(&owned_by_other.header.id).unwrap().unwrap();
    assert_eq!(other_node.owner, "agent:other");
    let del_err = eng
        .delete(DeleteKnowledgeReq {
            id: owned_by_other.header.id,
            author: Some("human:admin".into()),
            ..Default::default()
        })
        .unwrap_err();
    assert!(del_err.contains("permission denied"), "err={del_err}");
}

#[test]
fn since_timestamp_cas_node_version_divergence_tombstones_and_gap_pruning() {
    let store = Arc::new(in_memory_store());
    let eng = KnowledgeEngine::new(store.clone(), KnowledgeConfig::default());

    let doc = eng
        .create(CreateKnowledgeReq {
            kind: Some("doc".into()),
            title: "CAS & Pruning".into(),
            body: Some(json!("v1")),
            ..Default::default()
        })
        .unwrap();

    // External AddTags bumps `node.version` to 2 while `artifact_version` stays 1.
    store
        .commit_as(
            &Caller::default(),
            &[],
            &[CommitOp::AddTags {
                id: doc.header.id.clone(),
                tags: vec!["extra".into()],
                actor: Caller::default().principal,
            }],
        )
        .unwrap();
    let bumped = store.node_get(&doc.header.id).unwrap().unwrap();
    assert_eq!(bumped.version, 2);

    // Passing `expected_version = node.version` (2) must FAIL CAS because `artifact_version` is 1.
    let mismatch_err = eng
        .update(UpdateKnowledgeReq {
            id: doc.header.id.clone(),
            expected_version: Some(2),
            body: Some(json!("should fail")),
            ..Default::default()
        })
        .unwrap_err();
    assert!(mismatch_err.contains("version conflict"), "err={mismatch_err}");

    // Delete v1 externally (creating a gap), then update to v22 -> v2..=v2 must still prune!
    store
        .commit_as(
            &Caller::default(),
            &[],
            &[CommitOp::DeleteNode {
                id: format!("{}:v1", doc.header.id),
                actor: Caller::default().principal,
            }],
        )
        .unwrap();
    for _ in 2..=22u64 {
        eng.update(UpdateKnowledgeReq {
            id: doc.header.id.clone(),
            body: Some(json!("bump")),
            ..Default::default()
        })
        .unwrap();
    }
    assert!(
        store
            .node_get(&format!("{}:v2", doc.header.id))
            .unwrap()
            .is_none_or(|n| n.deleted),
        "v2 should be pruned even though v1 was already deleted"
    );

    // Delete `doc` -> removed from search index and Store node_get.
    eng.delete(DeleteKnowledgeReq {
        id: doc.header.id.clone(),
        ..Default::default()
    })
    .unwrap();
    assert!(store.node_get(&doc.header.id).unwrap().is_none());

    // `since` parsing: epoch ms, RFC3339, UTC datetime, and fail-closed invalid string.
    let recent = eng
        .create(CreateKnowledgeReq {
            title: "Timestamp Item".into(),
            body: Some(json!("recent item")),
            ..Default::default()
        })
        .unwrap();
    // Creating with an existing live ID fails with `id conflict`.
    let dup_err = eng
        .create(CreateKnowledgeReq {
            id: Some(recent.header.id.clone()),
            title: "Dup live".into(),
            ..Default::default()
        })
        .unwrap_err();
    assert!(dup_err.contains("already exists"), "err={dup_err}");
    let ok_rfc = eng
        .search(SearchKnowledgeReq {
            query: Some("Timestamp".into()),
            since: Some(json!("2020-01-01T00:00:00Z")),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(ok_rfc.total, 1);
    assert_eq!(ok_rfc.items[0].id, recent.header.id);

    let future_utc = eng
        .search(SearchKnowledgeReq {
            query: Some("Timestamp".into()),
            since: Some(json!("2099-01-01 00:00:00")),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(future_utc.total, 0);

    let bad_since = eng
        .search(SearchKnowledgeReq {
            since: Some(json!("not-a-timestamp")),
            ..Default::default()
        })
        .unwrap_err();
    assert!(bad_since.contains("invalid 'since'"), "err={bad_since}");
}

#[test]
fn m0_2_multi_user_knowledge_owner_check_and_zero_owner_artifacts() {
    use impromptu_store::{NodePutReq, NodeQuery, DEFAULT_HUMAN_PRINCIPAL};

    let store = Arc::new(in_memory_store().with_multi_user(true).unwrap());
    let alice = Caller::human("alice").unwrap();
    let bob = Caller::human("bob").unwrap();

    // 1. Even with zero provisioned owners in Store, `human:owner` is NEVER treated as owner on MultiUser.
    let eng_default = KnowledgeEngine::with_caller(
        store.clone(),
        KnowledgeConfig::default(),
        Caller::raw(DEFAULT_HUMAN_PRINCIPAL),
    );
    assert!(!eng_default.is_owner_caller().unwrap());

    // Provision `human:alice` with `role:owner` via internal store caller (and `human:bob` without).
    store
        .node_put(
            &Caller::store(),
            NodePutReq {
                id: Some("human:alice".into()),
                tags: vec!["human".into(), "role:owner".into()],
                body: json!({ "name": "Alice" }),
                expected_version: None,
            },
        )
        .unwrap();
    let eng_alice =
        KnowledgeEngine::with_caller(store.clone(), KnowledgeConfig::default(), alice.clone());
    let eng_bob =
        KnowledgeEngine::with_caller(store.clone(), KnowledgeConfig::default(), bob.clone());
    assert!(eng_alice.is_owner_caller().unwrap());
    assert!(!eng_bob.is_owner_caller().unwrap());

    // Alice writes an owner_only knowledge item and a shared note; Bob writes a shared note.
    let secret = eng_alice
        .create(CreateKnowledgeReq {
            title: "Alice Private Decision".into(),
            kind: Some("decision".into()),
            body: Some("confidential".into()),
            tags: vec!["visibility:owner_only".into()],
            ..Default::default()
        })
        .unwrap();
    assert!(eng_bob.read(ReadKnowledgeReq { id: secret.header.id.clone(), ..Default::default() }).is_err());
    assert_eq!(
        eng_alice.read(ReadKnowledgeReq { id: secret.header.id.clone(), ..Default::default() }).unwrap().body,
        "confidential"
    );
    eng_bob
        .create(CreateKnowledgeReq {
            title: "Bob Shared Note".into(),
            kind: Some("note".into()),
            body: Some("team note".into()),
            ..Default::default()
        })
        .unwrap();

    for n in store.node_query(NodeQuery::default()).unwrap() {
        assert!(
            !n.id.contains(DEFAULT_HUMAN_PRINCIPAL) && n.owner != DEFAULT_HUMAN_PRINCIPAL,
            "unexpected human:owner node: {n:?}"
        );
    }
    for ev in store.events_since(0, None).unwrap() {
        assert!(
            ev.actor != DEFAULT_HUMAN_PRINCIPAL && ev.target != DEFAULT_HUMAN_PRINCIPAL,
            "unexpected human:owner event: {ev:?}"
        );
    }
}

#[tokio::test]
async fn inproc_knowledge_tools_route_via_store_router_and_turn_store_scope() {
    use impromptu_store::adapter::{StoreAccessMode, TRUSTED_TURN_STORE};
    use impromptu_store::tools::{StoreRouter, StoreSlot, TurnStoreScope};
    use impromptu_core::tool::TrustedConfig;

    let personal = in_memory_store();
    let team_a = in_memory_store();
    let router = StoreRouter::from_stores(vec![
        StoreSlot {
            alias: "personal".into(),
            store: personal.clone(),
            default_caller: Caller::new("agent:alice-personal"),
            primary: true,
        },
        StoreSlot {
            alias: "team-a".into(),
            store: team_a.clone(),
            default_caller: Caller::new("agent:alice--lead"),
            primary: false,
        },
    ])
    .unwrap();

    let mut ctx = Context::new();
    router.clone().register(&mut ctx);
    Knowledge::with_caller(
        Arc::new(personal.clone()),
        KnowledgeConfig::default(),
        Caller::new("agent:alice-personal"),
    )
    .register(&mut ctx)
    .unwrap();
    let create = ctx.funcs.iter().find(|f| f.name == "knowledge_create").unwrap().clone();
    let read = ctx.funcs.iter().find(|f| f.name == "knowledge_read").unwrap().clone();

    let mut team_ctx = Context::new();
    team_ctx.extensions.insert(router.clone());
    TrustedConfig::set_on(&mut team_ctx, "principal", json!("agent:alice-personal"));
    TrustedConfig::set_on(
        &mut team_ctx,
        "stores",
        json!({
            "personal": { "principal": "agent:alice-personal", "primary": true, "mode": "rw" },
            "team-a": { "principal": "agent:alice--lead", "primary": false, "mode": "rw" },
        }),
    );
    TrustedConfig::set_on(
        &mut team_ctx,
        TRUSTED_TURN_STORE,
        serde_json::to_value(TurnStoreScope {
            origin_alias: "team-a".into(),
            origin_profile: "shared".into(),
            origin_remote: true,
            allowed_read: vec!["team-a".into()],
            allowed_write: vec!["team-a".into()],
            ..Default::default()
        })
        .unwrap(),
    );
    let team_ctx = Arc::new(team_ctx);
    let args = json!({ "title": "Inproc Team Doc", "body": "hello" });
    let out = create
        .invoke(
            Input::new("knowledge_create", Event::new("tool.call", args.clone()), 1)
                .with_ctx(Arc::clone(&team_ctx)),
            None,
        )
        .await
        .expect("inproc team-a create");
    assert!(args.get("store").is_none());
    let id = out.value["id"].as_str().unwrap().to_string();
    assert_eq!(personal.head_seq().unwrap(), 0, "personal must stay untouched");
    assert_eq!(team_a.node_get(&id).unwrap().unwrap().owner, "agent:alice--lead");

    let denied = read
        .invoke(
            Input::new(
                "knowledge_read",
                Event::new("tool.call", json!({ "id": id, "store": "personal" })),
                1,
            )
            .with_ctx(Arc::clone(&team_ctx)),
            None,
        )
        .await
        .expect_err("personal read denied on team-a turn");
    assert!(denied.contains("permission denied"), "{denied}");

    // Read-only mode in StoreRouter blocks writes while allowing reads.
    let mut ro_ctx = Context::new();
    ro_ctx.extensions.insert(router.with_mode("team-a", StoreAccessMode::Ro));
    TrustedConfig::set_on(
        &mut ro_ctx,
        TRUSTED_TURN_STORE,
        serde_json::to_value(TurnStoreScope {
            origin_alias: "team-a".into(),
            allowed_read: vec!["team-a".into()],
            allowed_write: vec!["team-a".into()],
            ..Default::default()
        })
        .unwrap(),
    );
    let ro_ctx = Arc::new(ro_ctx);
    read.invoke(
        Input::new("knowledge_read", Event::new("tool.call", json!({ "id": id })), 1)
            .with_ctx(Arc::clone(&ro_ctx)),
        None,
    )
    .await
    .expect("ro read succeeds");
    let ro_err = create
        .invoke(
            Input::new("knowledge_create", Event::new("tool.call", json!({ "title": "No" })), 1)
                .with_ctx(ro_ctx),
            None,
        )
        .await
        .expect_err("ro write denied");
    assert!(ro_err.contains("mode=ro"), "{ro_err}");
}

#[tokio::test]
async fn m1_3b_memory_context_hydration_and_owner_scoped_strictly_to_origin_alias() {
    use impromptu_store::adapter::TRUSTED_TURN_STORE;
    use impromptu_store::tools::{StoreRouter, StoreSlot, TurnStoreScope};
    use impromptu_core::tool::TrustedConfig;

    let personal = in_memory_store();
    let team_a = in_memory_store();
    let seed = |store: &Store, caller: &str, title: &str, kind: &str, tags: Vec<&str>, body: &str| {
        KnowledgeEngine::with_caller(
            Arc::new(store.clone()),
            KnowledgeConfig::default(),
            Caller::new(caller),
        )
        .create(CreateKnowledgeReq {
            title: title.into(),
            kind: Some(kind.into()),
            scope: Some("shared".into()),
            tags: tags.into_iter().map(str::to_string).collect(),
            body: Some(json!(body)),
            ..Default::default()
        })
        .unwrap();
    };
    seed(&personal, "human:alice", "PERSONAL_DEC_CANARY", "decision", vec![], "PERSONAL_DEC_CANARY");
    seed(&personal, "human:alice", "PERSONAL_KB_CANARY", "doc", vec!["kb:index"], "PERSONAL_KB_CANARY");
    seed(&team_a, "human:bob", "TEAM_DEC_PUBLIC", "decision", vec![], "TEAM_DEC_PUBLIC");
    seed(&team_a, "human:bob", "TEAM_KB_PUBLIC", "doc", vec!["kb:index"], "TEAM_KB_PUBLIC");
    seed(
        &team_a,
        "human:bob",
        "TEAM_OWNER_ONLY_CANARY",
        "decision",
        vec!["visibility:owner_only"],
        "TEAM_OWNER_ONLY_CANARY",
    );

    let router = StoreRouter::from_stores(vec![
        StoreSlot {
            alias: "personal".into(),
            store: personal.clone(),
            default_caller: Caller::new("human:alice"),
            primary: true,
        },
        StoreSlot {
            alias: "team-a".into(),
            store: team_a.clone(),
            default_caller: Caller::new("human:alice"),
            primary: false,
        },
    ])
    .unwrap();

    // human:alice is owner of personal, NOT owner of team-a.
    let mut ctx = Context::new();
    ctx.enable_memory_state();
    router.clone().register(&mut ctx);
    let knowledge = Knowledge::with_caller(
        Arc::new(personal),
        KnowledgeConfig {
            provenance_mode: Some(impromptu_knowledge::ProvenanceMode::SingleUser),
            owners: vec!["human:alice".into()],
            ..Default::default()
        },
        Caller::new("human:alice"),
    )
    .with_store_host(Arc::new(impromptu_store::tools::DefaultPluginStoreHost));
    knowledge.register(&mut ctx).unwrap();

    let mk_ctx = |scope: TurnStoreScope| {
        let mut c = Context::new();
        c.extensions.insert(router.clone());
        TrustedConfig::set_on(&mut c, "principal", json!("human:alice"));
        TrustedConfig::set_on(
            &mut c,
            "stores",
            json!({
                "personal": { "principal": "human:alice", "primary": true, "mode": "rw", "profile": "personal" },
                "team-a": { "principal": "human:alice", "primary": false, "mode": "rw", "profile": "shared", "remote": true }
            }),
        );
        TrustedConfig::set_on(&mut c, TRUSTED_TURN_STORE, serde_json::to_value(scope).unwrap());
        Arc::new(c)
    };
    let apply_patch = |patch: impromptu_knowledge::MemoryStatePatch, mut st: State| {
        st.apply_patch(patch);
        st
    };

    // 1. Personal turn.start hydrates personal canary.
    let p_ctx = mk_ctx(TurnStoreScope {
        origin_alias: "personal".into(),
        origin_profile: "personal".into(),
        allowed_read: vec!["personal".into(), "team-a".into()],
        allowed_write: vec!["personal".into()],
        ..Default::default()
    });
    let p_inp = Input::new("knowledge", Event::new("turn.start", json!({})), 1).with_ctx(p_ctx);
    let p_patch = knowledge.turn_start_patch_for_input(Some(&p_inp), &State::default()).unwrap();
    let p_state = apply_patch(p_patch, State::default());
    assert!(p_state.system_prompt.contains("PERSONAL_DEC_CANARY"));

    // 2. team-a turn.start (even if handed stale personal StartupMemoryState!) hydrates ONLY
    //    team-a public items, NEVER personal canaries, and NEVER team-a owner_only via personal owners.
    let stale = State {
        plugin_state: p_state.plugin_state.clone(),
        ..State::default()
    };
    let team_scope = TurnStoreScope {
        origin_alias: "team-a".into(),
        origin_profile: "shared".into(),
        origin_remote: true,
        acl_hash: "sec".into(),
        allowed_read: vec!["team-a".into()],
        allowed_write: vec!["team-a".into()],
        ..Default::default()
    };
    let t_ctx = mk_ctx(team_scope);
    let t_inp =
        Input::new("knowledge", Event::new("turn.start", json!({})), 2).with_ctx(Arc::clone(&t_ctx));
    let t_patch = knowledge.turn_start_patch_for_input(Some(&t_inp), &stale).unwrap();
    let t_state = apply_patch(t_patch, State::default());
    assert!(t_state.system_prompt.contains("TEAM_DEC_PUBLIC"), "got: {}", t_state.system_prompt);
    assert!(!t_state.system_prompt.contains("PERSONAL_"), "leaked personal: {}", t_state.system_prompt);
    assert!(!t_state.system_prompt.contains("TEAM_OWNER_ONLY_CANARY"), "leaked owner_only: {}", t_state.system_prompt);
    assert!(!t_state.system_prompt.contains("human:alice"), "leaked personal owner banner: {}", t_state.system_prompt);

    // 3. team-a compaction.done refreshes ONLY team-a KB.
    let cd_inp = Input::new("knowledge", Event::new("compaction.done", json!({"freed_tokens": 500})), 2)
        .with_ctx(t_ctx);
    let cd_patch = knowledge
        .compaction_done_patch_for_input(Some(&cd_inp), &json!({"freed_tokens": 500}))
        .unwrap();
    let cd_state = apply_patch(cd_patch, State::default());
    let cd_dump = json!(cd_state.messages).to_string();
    assert!(cd_dump.contains("TEAM_KB_PUBLIC") && !cd_dump.contains("PERSONAL_"), "{cd_dump}");

    // 4. Unknown/missing origin_alias fails closed (never falls back to personal).
    let ghost_ctx = mk_ctx(TurnStoreScope {
        origin_alias: "ghost".into(),
        origin_profile: "shared".into(),
        allowed_read: vec!["ghost".into()],
        ..Default::default()
    });
    let ghost_ts = Input::new("knowledge", Event::new("turn.start", json!({})), 3)
        .with_ctx(Arc::clone(&ghost_ctx));
    let ghost_cd = Input::new("knowledge", Event::new("compaction.done", json!({"freed_tokens": 10})), 3)
        .with_ctx(ghost_ctx);
    assert!(knowledge.turn_start_patch_for_input(Some(&ghost_ts), &State::default()).is_err());
    assert!(knowledge
        .compaction_done_patch_for_input(Some(&ghost_cd), &json!({"freed_tokens": 10}))
        .is_err());
}

#[tokio::test]
async fn m1_3b_store_members_owner_and_scoped_tenancy_isolation() {
    use impromptu_core::plugin::HostContext;
    use impromptu_store::adapter::TRUSTED_TURN_STORE;
    use impromptu_store::orm::{ColSpec, ColType, SqlVal, TableSpec};
    use impromptu_store::tools::{StoreRouter, StoreSlot, TurnStoreScope};
    use impromptu_core::tool::TrustedConfig;
    use std::collections::BTreeMap;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    // 1. Populated `store_members` governs `is_owner_caller` when static `owners` is empty.
    let members_store = in_memory_store();
    members_store
        .commit_as(
            &Caller::store(),
            &[],
            &[CommitOp::PutNode {
                id: Some("human:alice".into()),
                tags: vec!["role:owner".into()],
                owner: "store".into(),
                body: json!({}),
            }],
        )
        .unwrap();
    members_store
        .ensure_table_spec(&TableSpec {
            name: "store_members".into(),
            primary_key: "principal".into(),
            columns: vec![
                ColSpec::new("principal", ColType::Text),
                ColSpec::new("role", ColType::Text),
                ColSpec::new("status", ColType::Text),
            ],
            indexes: Vec::new(),
            versioned: true,
        })
        .unwrap();
    let rows: Vec<CommitOp> = [
        ("human:dana", "owner", "active"),
        ("human:alice", "member", "active"),
        ("human:eve", "owner", "revoked"),
        ("human:frank", "owner", "suspended"),
        ("human:bad", "bogus", "active"),
    ]
    .into_iter()
    .map(|(p, r, s)| CommitOp::TablePut {
        table: "store_members".into(),
        pk: SqlVal::Text(p.into()),
        values: BTreeMap::from([
            ("principal".into(), SqlVal::Text(p.into())),
            ("role".into(), SqlVal::Text(r.into())),
            ("status".into(), SqlVal::Text(s.into())),
        ]),
        actor: "store".into(),
        silent: false,
    })
    .collect();
    members_store.commit_as(&Caller::store(), &[], &rows).unwrap();
    let check_owner = |principal: &str| {
        KnowledgeEngine::with_caller(
            Arc::new(members_store.clone()),
            KnowledgeConfig::default(),
            Caller::new(principal),
        )
        .is_owner_caller()
    };
    assert_eq!(check_owner("human:dana"), Ok(true));
    assert_eq!(check_owner("human:alice"), Ok(false));
    assert_eq!(check_owner("human:eve"), Ok(false));
    assert_eq!(check_owner("human:frank"), Ok(false));
    assert_eq!(check_owner("human:owner"), Ok(false));
    assert_eq!(check_owner("human:unlisted"), Ok(false));
    assert!(check_owner("human:bad").is_err());

    // 2. `[stores.team-a.plugins.rbac.tenancy]` scopes owners strictly to `team-a` and ignores
    //    global `[plugins.rbac.tenancy]` on both `team-a` and unconfigured `team-b`.
    struct DirGuard(PathBuf);
    impl Drop for DirGuard {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    static SEQ: AtomicU64 = AtomicU64::new(1);
    let dir = std::env::temp_dir().join(format!(
        "ik-tenancy-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let _guard = DirGuard(dir.clone());
    let cfg_path = dir.join("config.toml");
    std::fs::write(
        &cfg_path,
        r#"
[plugins.rbac.tenancy]
mode = "single_user"
owner = "human:alice"

[stores.team-a.plugins.rbac.tenancy]
mode = "multi_user"
owners = ["human:bob"]
"#,
    )
    .unwrap();

    let personal = in_memory_store();
    let team_a = in_memory_store();
    let team_b = in_memory_store();
    for (store, title) in [(&team_a, "TEAM_A_OWNER_ONLY"), (&team_b, "TEAM_B_OWNER_ONLY")] {
        KnowledgeEngine::with_caller(
            Arc::new(store.clone()),
            KnowledgeConfig::default(),
            Caller::new("human:bob"),
        )
        .create(CreateKnowledgeReq {
            title: title.into(),
            kind: Some("decision".into()),
            scope: Some("shared".into()),
            tags: vec!["visibility:owner_only".into()],
            body: Some(json!(title)),
            ..Default::default()
        })
        .unwrap();
    }
    let router = StoreRouter::from_stores(vec![
        StoreSlot {
            alias: "personal".into(),
            store: personal.clone(),
            default_caller: Caller::new("human:alice"),
            primary: true,
        },
        StoreSlot {
            alias: "team-a".into(),
            store: team_a,
            default_caller: Caller::new("human:alice"),
            primary: false,
        },
        StoreSlot {
            alias: "team-b".into(),
            store: team_b,
            default_caller: Caller::new("human:alice"),
            primary: false,
        },
    ])
    .unwrap();

    let mut ctx = Context::new();
    ctx.enable_memory_state();
    TrustedConfig::set_on(&mut ctx, "config_path", json!(cfg_path.display().to_string()));
    router.clone().register(&mut ctx);
    let knowledge = Knowledge::with_caller(
        Arc::new(personal),
        KnowledgeConfig::default(),
        Caller::new("human:alice"),
    )
    .with_store_host(Arc::new(impromptu_store::tools::DefaultPluginStoreHost))
    .with_host_context(&HostContext {
        config_path: Some(cfg_path.clone()),
        ..HostContext::default()
    })
    .unwrap();
    knowledge.register(&mut ctx).unwrap();

    let hydrate = |alias: &str, principal: &str| {
        let mut c = Context::new();
        c.extensions.insert(router.clone());
        TrustedConfig::set_on(&mut c, "principal", json!(principal));
        TrustedConfig::set_on(
            &mut c,
            "stores",
            json!({
                "personal": { "principal": "human:alice", "primary": true, "mode": "rw", "profile": "personal" },
                "team-a": { "principal": principal, "primary": false, "mode": "rw", "profile": "shared", "remote": true },
                "team-b": { "principal": principal, "primary": false, "mode": "rw", "profile": "shared", "remote": true }
            }),
        );
        TrustedConfig::set_on(
            &mut c,
            TRUSTED_TURN_STORE,
            serde_json::to_value(TurnStoreScope {
                origin_alias: alias.into(),
                origin_profile: "shared".into(),
                origin_remote: true,
                allowed_read: vec![alias.into()],
                allowed_write: vec![alias.into()],
                ..Default::default()
            })
            .unwrap(),
        );
        let knowledge = knowledge.clone();
        async move {
            let inp = Input::new("knowledge", Event::new("turn.start", json!({})), 1)
                .with_ctx(Arc::new(c));
            let patch = knowledge
                .turn_start_patch_for_input(Some(&inp), &State::default())
                .unwrap();
            let mut st = State::default();
            st.apply_patch(patch);
            st.system_prompt
        }
    };

    let bob_a = hydrate("team-a", "human:bob").await;
    assert!(bob_a.contains("TEAM_A_OWNER_ONLY"), "team-a scoped owner must see owner_only: {bob_a}");
    assert!(!bob_a.contains("human:alice"), "global owner leaked into team-a: {bob_a}");
    let alice_a = hydrate("team-a", "human:alice").await;
    assert!(!alice_a.contains("TEAM_A_OWNER_ONLY"), "global owner must not own team-a: {alice_a}");
    let alice_b = hydrate("team-b", "human:alice").await;
    assert!(!alice_b.contains("TEAM_B_OWNER_ONLY"), "global owner must not own team-b: {alice_b}");
}

mod owner_caller_auth_tests {
    use super::*;
    use impromptu_core::lock_or_recover;
    use impromptu_core::state::{
        CommitError, CommitMeta, CommitResult, Handle, Node, StoreBackend, StoreRead,
        StoreReadResult, StoreSubscription, TableSchema, TableSpec, WatchFilter,
        DEFAULT_HUMAN_PRINCIPAL,
    };
    use impromptu_knowledge::{ProvenanceMode, VISIBILITY_OWNER_ONLY_TAG};
    use impromptu_store::orm::{ColSpec, ColType, SqlVal};
    use impromptu_store::policy::STORE_META_NODE_ID;
    use impromptu_store::MemoryBackend;
    use std::collections::BTreeMap;
    use std::sync::Mutex;

    const REVOKED_TAGS: [&str; 4] =
        ["disabled", "status:suspended", "role:revoked", "rbac:denied"];

    #[derive(Clone)]
    enum NodeOverride {
        Err(String),
        Tombstone(Vec<String>),
    }

    #[derive(Default)]
    struct BackendState {
        total_reads: usize,
        table_reads: usize,
        store_meta_reads: usize,
        ensure_table_calls: usize,
        last_nodes_exclude_tags: Option<Vec<String>>,
        table_get_err: Option<String>,
        table_query_err: Option<String>,
        node_overrides: BTreeMap<String, NodeOverride>,
        extra_query_nodes: Vec<Node>,
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    struct ReadCounts {
        total_reads: usize,
        table_reads: usize,
        store_meta_reads: usize,
        ensure_table_calls: usize,
    }

    struct CountingFaultBackend {
        inner: MemoryBackend,
        state: Mutex<BackendState>,
    }

    impl CountingFaultBackend {
        fn new_store() -> (Arc<Self>, Arc<Store>) {
            let backend = Arc::new(Self {
                inner: MemoryBackend::new(),
                state: Mutex::new(BackendState::default()),
            });
            let dyn_backend: Arc<dyn StoreBackend> = Arc::clone(&backend) as Arc<dyn StoreBackend>;
            (backend, Arc::new(Store::from_backend(dyn_backend)))
        }

        fn reset_counts(&self) {
            let mut st = lock_or_recover(&self.state);
            st.total_reads = 0;
            st.table_reads = 0;
            st.store_meta_reads = 0;
            st.ensure_table_calls = 0;
            st.last_nodes_exclude_tags = None;
        }

        fn counts(&self) -> ReadCounts {
            let st = lock_or_recover(&self.state);
            ReadCounts {
                total_reads: st.total_reads,
                table_reads: st.table_reads,
                store_meta_reads: st.store_meta_reads,
                ensure_table_calls: st.ensure_table_calls,
            }
        }

        fn last_nodes_exclude_tags(&self) -> Option<Vec<String>> {
            lock_or_recover(&self.state).last_nodes_exclude_tags.clone()
        }

        fn set_table_get_err(&self, err: Option<&str>) {
            lock_or_recover(&self.state).table_get_err = err.map(str::to_string);
        }

        fn set_table_query_err(&self, err: Option<&str>) {
            lock_or_recover(&self.state).table_query_err = err.map(str::to_string);
        }

        fn set_node_override(&self, id: &str, ov: Option<NodeOverride>) {
            let mut st = lock_or_recover(&self.state);
            match ov {
                Some(v) => {
                    st.node_overrides.insert(id.to_string(), v);
                }
                None => {
                    st.node_overrides.remove(id);
                }
            }
        }

        fn set_extra_query_nodes(&self, nodes: Vec<Node>) {
            lock_or_recover(&self.state).extra_query_nodes = nodes;
        }
    }

    impl StoreBackend for CountingFaultBackend {
        fn ensure_table(&self, schema: &TableSchema) -> Result<(), String> {
            lock_or_recover(&self.state).ensure_table_calls += 1;
            self.inner.ensure_table(schema)
        }

        fn ensure_table_spec(&self, spec: &TableSpec) -> Result<(), String> {
            lock_or_recover(&self.state).ensure_table_calls += 1;
            self.inner.ensure_table_spec(spec)
        }

        fn commit(
            &self,
            preconditions: &[Precondition],
            ops: &[CommitOp],
        ) -> Result<CommitResult, CommitError> {
            self.inner.commit(preconditions, ops)
        }

        fn commit_with_meta(
            &self,
            caller: &str,
            preconditions: &[Precondition],
            ops: &[CommitOp],
            meta: &CommitMeta,
        ) -> Result<CommitResult, CommitError> {
            self.inner.commit_with_meta(caller, preconditions, ops, meta)
        }

        fn commit_as_caller(
            &self,
            caller: &str,
            preconditions: &[Precondition],
            ops: &[CommitOp],
            delegated_tags: &[String],
        ) -> Result<CommitResult, CommitError> {
            self.inner
                .commit_as_caller(caller, preconditions, ops, delegated_tags)
        }

        fn read(&self, req: StoreRead) -> Result<StoreReadResult, String> {
            let (node_ov, extra_nodes) = {
                let mut st = lock_or_recover(&self.state);
                st.total_reads += 1;
                match &req {
                    StoreRead::Node { id } => {
                        if id == STORE_META_NODE_ID {
                            st.store_meta_reads += 1;
                        }
                        (st.node_overrides.get(id).cloned(), Vec::new())
                    }
                    StoreRead::Nodes { exclude_tags, .. } => {
                        st.last_nodes_exclude_tags = Some(exclude_tags.clone());
                        (None, st.extra_query_nodes.clone())
                    }
                    _ => (None, Vec::new()),
                }
            };
            if let (StoreRead::Node { id }, Some(ov)) = (&req, node_ov) {
                return match ov {
                    NodeOverride::Err(msg) => Err(msg),
                    NodeOverride::Tombstone(tags) => Ok(StoreReadResult::Node(Some(Node {
                        id: id.clone(),
                        tags,
                        owner: "store".into(),
                        body: json!({}),
                        version: 2,
                        updated_at: 1,
                        deleted: true,
                    }))),
                };
            }
            let mut res = self.inner.read(req)?;
            if !extra_nodes.is_empty() {
                if let StoreReadResult::Nodes(ref mut nodes) = res {
                    nodes.extend(extra_nodes);
                }
            }
            Ok(res)
        }

        fn try_read_table_spec(
            &self,
            spec: &TableSpec,
            req: StoreRead,
        ) -> Result<Option<StoreReadResult>, String> {
            let injected = {
                let mut st = lock_or_recover(&self.state);
                st.total_reads += 1;
                st.table_reads += 1;
                if spec.name == "store_members" {
                    match &req {
                        StoreRead::TableGet { .. } => st.table_get_err.clone(),
                        StoreRead::TableQuery { .. } => st.table_query_err.clone(),
                        _ => None,
                    }
                } else {
                    None
                }
            };
            if let Some(err) = injected {
                return Err(err);
            }
            self.inner.try_read_table_spec(spec, req)
        }

        fn subscribe(&self, handles: &[Handle]) -> StoreSubscription {
            self.inner.subscribe(handles)
        }

        fn subscribe_all(&self) -> StoreSubscription {
            self.inner.subscribe_all()
        }

        fn subscribe_filtered(
            &self,
            handles: Option<&[Handle]>,
            filter: &WatchFilter,
        ) -> StoreSubscription {
            self.inner.subscribe_filtered(handles, filter)
        }

        fn deleted_node_tags(&self, id: &str) -> Option<Vec<String>> {
            self.inner.deleted_node_tags(id)
        }

        fn isolate_edge_kind(&self, kind: &str) {
            self.inner.isolate_edge_kind(kind);
        }

        fn isolated_edge_kinds(&self) -> Vec<String> {
            self.inner.isolated_edge_kinds()
        }

        fn now_ms(&self) -> i64 {
            self.inner.now_ms()
        }
    }

    fn ensure_store_members(store: &Store) {
        store
            .ensure_table_spec(&TableSpec {
                name: "store_members".into(),
                primary_key: "principal".into(),
                columns: vec![
                    ColSpec::new("principal", ColType::Text),
                    ColSpec::new("role", ColType::Text),
                    ColSpec::new("status", ColType::Text),
                ],
                indexes: Vec::new(),
                versioned: true,
            })
            .unwrap();
    }

    fn put_member(store: &Store, principal: &str, role: &str, status: &str) {
        store
            .commit_as(
                &Caller::store(),
                &[],
                &[CommitOp::TablePut {
                    table: "store_members".into(),
                    pk: SqlVal::Text(principal.into()),
                    values: BTreeMap::from([
                        ("principal".into(), SqlVal::Text(principal.into())),
                        ("role".into(), SqlVal::Text(role.into())),
                        ("status".into(), SqlVal::Text(status.into())),
                    ]),
                    actor: "store".into(),
                    silent: false,
                }],
            )
            .unwrap();
    }

    fn delete_member(store: &Store, principal: &str) {
        store
            .commit_as(
                &Caller::store(),
                &[],
                &[CommitOp::TableDelete {
                    table: "store_members".into(),
                    pk: SqlVal::Text(principal.into()),
                    actor: "store".into(),
                    silent: false,
                }],
            )
            .unwrap();
    }

    fn put_actor_node(store: &Store, id: &str, tags: &[&str]) {
        store
            .commit_as(
                &Caller::store(),
                &[],
                &[CommitOp::PutNode {
                    id: Some(id.into()),
                    tags: tags.iter().map(|&t| t.to_string()).collect(),
                    owner: "store".into(),
                    body: json!({}),
                }],
            )
            .unwrap();
    }

    fn delete_actor_node(store: &Store, id: &str) {
        store
            .commit_as(
                &Caller::store(),
                &[],
                &[CommitOp::DeleteNode {
                    id: id.into(),
                    actor: "store".into(),
                }],
            )
            .unwrap();
    }

    fn make_node(id: &str, tags: &[&str], deleted: bool) -> Node {
        Node {
            id: id.into(),
            tags: tags.iter().map(|&t| t.to_string()).collect(),
            owner: "store".into(),
            body: json!({}),
            version: 1,
            updated_at: 1,
            deleted,
        }
    }

    fn engine(store: &Arc<Store>, cfg: KnowledgeConfig, principal: &str) -> KnowledgeEngine {
        KnowledgeEngine::with_caller(store.clone(), cfg, Caller::raw(principal))
    }

    #[test]
    fn owner_caller_store_members_overrides_static_config_owners() {
        for with_meta in [false, true] {
            let (backend, store) = CountingFaultBackend::new_store();
            if with_meta {
                store.set_multi_user(true).unwrap();
            }
            put_actor_node(&store, "human:alice", &["actor", "human", "role:owner"]);
            ensure_store_members(&store);
            put_member(&store, "human:alice", "owner", "active");
            put_member(&store, "human:dana", "member", "active");

            let static_cfg = KnowledgeConfig {
                provenance_mode: Some(ProvenanceMode::SingleUser),
                owners: vec!["human:alice".into()],
                ..Default::default()
            };
            let static_mu_cfg = KnowledgeConfig {
                provenance_mode: Some(ProvenanceMode::MultiUser),
                owners: vec!["human:alice".into()],
                ..Default::default()
            };
            let alice_eng = engine(&store, static_cfg.clone(), "human:alice");
            let alice_mu_eng = engine(&store, static_mu_cfg, "human:alice");
            let dana_eng = engine(&store, static_cfg.clone(), "human:dana");

            assert_eq!(alice_eng.is_owner_caller(), Ok(true), "with_meta={with_meta}");
            assert_eq!(dana_eng.is_owner_caller(), Ok(false), "with_meta={with_meta}");

            let secret_dec = alice_eng
                .create(CreateKnowledgeReq {
                    kind: Some("decision".into()),
                    scope: Some("shared".into()),
                    title: "OWNER_SECRET_DECISION_TOKEN".into(),
                    summary: Some("OWNER_SECRET_DECISION_TOKEN".into()),
                    body: Some(json!("OWNER_SECRET_DECISION_BODY")),
                    tags: vec![VISIBILITY_OWNER_ONLY_TAG.into()],
                    ..Default::default()
                })
                .unwrap();
            let secret_kb = alice_eng
                .create(CreateKnowledgeReq {
                    kind: Some("doc".into()),
                    title: "OWNER_SECRET_KB_TOKEN".into(),
                    body: Some(json!("OWNER_SECRET_KB_BODY")),
                    tags: vec!["kb:index".into(), VISIBILITY_OWNER_ONLY_TAG.into()],
                    ..Default::default()
                })
                .unwrap();
            let public_dec = alice_eng
                .create(CreateKnowledgeReq {
                    kind: Some("decision".into()),
                    scope: Some("shared".into()),
                    title: "PUBLIC_SHARED_DECISION".into(),
                    summary: Some("PUBLIC_SHARED_DECISION".into()),
                    body: Some(json!("PUBLIC_SHARED_BODY")),
                    ..Default::default()
                })
                .unwrap();
            alice_eng
                .create(CreateKnowledgeReq {
                    kind: Some("doc".into()),
                    title: "PUBLIC_SHARED_KB".into(),
                    body: Some(json!("PUBLIC_SHARED_KB_BODY")),
                    tags: vec!["kb:index".into()],
                    ..Default::default()
                })
                .unwrap();

            assert_eq!(
                alice_eng
                    .read(ReadKnowledgeReq {
                        id: secret_dec.header.id.clone(),
                        ..Default::default()
                    })
                    .unwrap()
                    .body,
                "OWNER_SECRET_DECISION_BODY"
            );
            let pre_hits = alice_eng
                .search(SearchKnowledgeReq {
                    query: Some("OWNER_SECRET_DECISION_TOKEN".into()),
                    ..Default::default()
                })
                .unwrap();
            assert!(pre_hits.items.iter().any(|h| h.id == secret_dec.header.id));

            // Promote `human:dana` and live-demote `human:alice` across every non-owner state.
            put_member(&store, "human:dana", "owner", "active");
            let demotions = [
                Some(("member", "active")),
                Some(("admin", "active")),
                Some(("guest", "active")),
                Some(("owner", "suspended")),
                Some(("owner", "revoked")),
                None,
            ];
            for state in demotions {
                match state {
                    Some((role, status)) => put_member(&store, "human:alice", role, status),
                    None => delete_member(&store, "human:alice"),
                }
                assert_eq!(
                    alice_eng.is_owner_caller(),
                    Ok(false),
                    "with_meta={with_meta} state={state:?}"
                );
                assert_eq!(
                    alice_mu_eng.is_owner_caller(),
                    Ok(false),
                    "with_meta={with_meta} state={state:?}"
                );
                assert_eq!(
                    dana_eng.is_owner_caller(),
                    Ok(true),
                    "with_meta={with_meta} state={state:?}"
                );

                let read_err = alice_eng
                    .read(ReadKnowledgeReq {
                        id: secret_dec.header.id.clone(),
                        ..Default::default()
                    })
                    .unwrap_err();
                assert!(read_err.contains("not found"), "state={state:?} err={read_err}");

                for query in [Some("OWNER_SECRET_DECISION_TOKEN".into()), None] {
                    let secret_hits = alice_eng
                        .search(SearchKnowledgeReq {
                            query,
                            ..Default::default()
                        })
                        .unwrap();
                    assert!(
                        secret_hits
                            .items
                            .iter()
                            .all(|h| h.id != secret_dec.header.id && h.id != secret_kb.header.id),
                        "state={state:?} leaked={:?}",
                        secret_hits.items
                    );
                }
                let public_hits = alice_eng
                    .search(SearchKnowledgeReq {
                        query: Some("PUBLIC_SHARED_DECISION".into()),
                        ..Default::default()
                    })
                    .unwrap();
                assert!(public_hits.items.iter().any(|h| h.id == public_dec.header.id));

                let upd_err = alice_eng
                    .update(UpdateKnowledgeReq {
                        id: secret_dec.header.id.clone(),
                        title: Some("TAMPERED".into()),
                        ..Default::default()
                    })
                    .unwrap_err();
                assert!(upd_err.contains("not found"), "state={state:?} err={upd_err}");

                let del_err = alice_eng
                    .delete(DeleteKnowledgeReq {
                        id: secret_dec.header.id.clone(),
                        ..Default::default()
                    })
                    .unwrap_err();
                assert!(del_err.contains("not found"), "state={state:?} err={del_err}");

                let ts = alice_eng.turn_start_memory_patch(&State::default()).unwrap();
                let sys = ts.append_system.as_deref().unwrap_or("");
                assert!(sys.contains("PUBLIC_SHARED_DECISION"), "state={state:?} sys={sys}");
                assert!(sys.contains("PUBLIC_SHARED_KB_BODY"), "state={state:?} sys={sys}");
                assert!(!sys.contains("OWNER_SECRET_DECISION_TOKEN"), "state={state:?} sys={sys}");
                assert!(!sys.contains("OWNER_SECRET_DECISION_BODY"), "state={state:?} sys={sys}");
                assert!(!sys.contains("OWNER_SECRET_KB_TOKEN"), "state={state:?} sys={sys}");
                assert!(!sys.contains("OWNER_SECRET_KB_BODY"), "state={state:?} sys={sys}");

                let cp = alice_eng
                    .compaction_done_patch(&json!({ "freed_tokens": 256 }))
                    .unwrap();
                let cp_text: String = cp
                    .append_messages
                    .iter()
                    .map(|m| m.content.as_str())
                    .collect();
                assert!(cp_text.contains("PUBLIC_SHARED_KB_BODY"), "state={state:?} cp={cp_text}");
                assert!(!cp_text.contains("OWNER_SECRET_KB_BODY"), "state={state:?} cp={cp_text}");
            }

            // Promoted `human:dana` accesses owner-only items despite stale `config.owners`.
            assert_eq!(
                dana_eng
                    .read(ReadKnowledgeReq {
                        id: secret_dec.header.id.clone(),
                        ..Default::default()
                    })
                    .unwrap()
                    .body,
                "OWNER_SECRET_DECISION_BODY"
            );
            let dana_hits = dana_eng
                .search(SearchKnowledgeReq {
                    query: Some("OWNER_SECRET_DECISION_TOKEN".into()),
                    ..Default::default()
                })
                .unwrap();
            assert!(dana_hits.items.iter().any(|h| h.id == secret_dec.header.id));
            let dana_ts = dana_eng.turn_start_memory_patch(&State::default()).unwrap();
            let dana_sys = dana_ts.append_system.as_deref().unwrap_or("");
            assert!(dana_sys.contains("OWNER_SECRET_DECISION_TOKEN"), "sys={dana_sys}");
            assert!(dana_sys.contains("OWNER_SECRET_KB_BODY"), "sys={dana_sys}");
            let dana_cp = dana_eng
                .compaction_done_patch(&json!({ "freed_tokens": 256 }))
                .unwrap();
            let dana_cp_text: String = dana_cp
                .append_messages
                .iter()
                .map(|m| m.content.as_str())
                .collect();
            assert!(dana_cp_text.contains("OWNER_SECRET_KB_BODY"), "cp={dana_cp_text}");
            dana_eng
                .update(UpdateKnowledgeReq {
                    id: secret_dec.header.id.clone(),
                    body: Some(json!("UPDATED_BY_DANA")),
                    ..Default::default()
                })
                .unwrap();
            dana_eng
                .delete(DeleteKnowledgeReq {
                    id: secret_dec.header.id.clone(),
                    ..Default::default()
                })
                .unwrap();

            // Malformed `role`/`status` and backend/permission errors never fall back to
            // `config.owners` or `role:owner`.
            let alice_no_cfg = engine(&store, KnowledgeConfig::default(), "human:alice");
            for (role, status, needle) in [
                ("bogus", "active", "invalid store_members role"),
                ("owner", "pending", "invalid store_members status"),
            ] {
                put_member(&store, "human:alice", role, status);
                for eng in [&alice_eng, &alice_no_cfg] {
                    let err = eng.is_owner_caller().unwrap_err();
                    assert!(err.contains(needle), "with_meta={with_meta} err={err}");
                }
                let read_err = alice_eng
                    .read(ReadKnowledgeReq {
                        id: secret_kb.header.id.clone(),
                        ..Default::default()
                    })
                    .unwrap_err();
                assert!(read_err.contains(needle), "with_meta={with_meta} err={read_err}");
            }

            for msg in [
                "permission denied: store_members",
                "backend unavailable: store_members",
            ] {
                backend.set_table_get_err(Some(msg));
                for eng in [&alice_eng, &alice_no_cfg] {
                    let err = eng.is_owner_caller().unwrap_err();
                    assert!(err.contains(msg), "with_meta={with_meta} err={err}");
                }
                let search_err = alice_eng
                    .search(SearchKnowledgeReq::default())
                    .unwrap_err();
                assert!(search_err.contains(msg), "with_meta={with_meta} err={search_err}");
            }
            backend.set_table_get_err(None);

            delete_member(&store, "human:alice");
            for msg in [
                "permission denied: store_members scan",
                "backend timeout: store_members",
            ] {
                backend.set_table_query_err(Some(msg));
                for eng in [&alice_eng, &alice_no_cfg] {
                    let err = eng.is_owner_caller().unwrap_err();
                    assert!(err.contains(msg), "with_meta={with_meta} err={err}");
                }
            }
            backend.set_table_query_err(None);
        }
    }

    #[test]
    fn owner_caller_enforces_all_four_revocation_tags_and_soft_delete() {
        let all_revoked: Vec<String> = REVOKED_TAGS.iter().map(|&t| t.to_string()).collect();

        // (a) Populated `store_members` active Owner (with and without static `config.owners`).
        for owners in [Vec::new(), vec!["human:alice".to_string()]] {
            let (backend, store) = CountingFaultBackend::new_store();
            ensure_store_members(&store);
            put_member(&store, "human:alice", "owner", "active");
            let alice = engine(
                &store,
                KnowledgeConfig {
                    owners: owners.clone(),
                    ..Default::default()
                },
                "human:alice",
            );
            assert_eq!(alice.is_owner_caller(), Ok(true), "owners={owners:?}");
            for tag in REVOKED_TAGS {
                put_actor_node(&store, "human:alice", &["actor", "human", "role:owner", tag]);
                assert_eq!(
                    alice.is_owner_caller(),
                    Ok(false),
                    "store_members owners={owners:?} tag={tag}"
                );
            }
            delete_actor_node(&store, "human:alice");
            assert_eq!(alice.is_owner_caller(), Ok(true), "owners={owners:?}");
            backend.set_node_override(
                "human:alice",
                Some(NodeOverride::Tombstone(all_revoked.clone())),
            );
            assert_eq!(alice.is_owner_caller(), Ok(true), "owners={owners:?}");
            backend.set_node_override(
                "human:alice",
                Some(NodeOverride::Err("node_get failed: members".into())),
            );
            let err = alice.is_owner_caller().unwrap_err();
            assert!(err.contains("node_get failed: members"), "err={err}");
        }

        // (b) Static `config.owners` with absent and empty `store_members`.
        for empty_table in [false, true] {
            let (backend, store) = CountingFaultBackend::new_store();
            if empty_table {
                ensure_store_members(&store);
            }
            let alice = engine(
                &store,
                KnowledgeConfig {
                    owners: vec!["human:alice".into()],
                    ..Default::default()
                },
                "human:alice",
            );
            assert_eq!(alice.is_owner_caller(), Ok(true), "empty_table={empty_table}");
            for tag in REVOKED_TAGS {
                put_actor_node(&store, "human:alice", &["actor", "human", "role:owner", tag]);
                assert_eq!(
                    alice.is_owner_caller(),
                    Ok(false),
                    "config.owners empty_table={empty_table} tag={tag}"
                );
            }
            delete_actor_node(&store, "human:alice");
            assert_eq!(alice.is_owner_caller(), Ok(true), "empty_table={empty_table}");
            backend.set_node_override(
                "human:alice",
                Some(NodeOverride::Tombstone(all_revoked.clone())),
            );
            assert_eq!(alice.is_owner_caller(), Ok(true), "empty_table={empty_table}");
            backend.set_node_override(
                "human:alice",
                Some(NodeOverride::Err("node_get failed: config".into())),
            );
            let err = alice.is_owner_caller().unwrap_err();
            assert!(err.contains("node_get failed: config"), "err={err}");
        }

        // (c) Empty-roster `role:owner` fallback and SingleUser bootstrap exclusion.
        let (backend, store) = CountingFaultBackend::new_store();
        ensure_store_members(&store);
        let alice = engine(&store, KnowledgeConfig::default(), "human:alice");
        let bootstrap = engine(&store, KnowledgeConfig::default(), DEFAULT_HUMAN_PRINCIPAL);

        for tag in REVOKED_TAGS {
            put_actor_node(&store, "human:alice", &["actor", "human", "role:owner", tag]);
            assert_eq!(alice.is_owner_caller(), Ok(false), "fallback tag={tag}");
            backend.reset_counts();
            assert_eq!(bootstrap.is_owner_caller(), Ok(true), "bootstrap tag={tag}");
            let mut got = backend
                .last_nodes_exclude_tags()
                .expect("bootstrap must query provisioned owners");
            got.sort();
            let mut want = all_revoked.clone();
            want.sort();
            assert_eq!(got, want, "bootstrap exclude_tags mismatch for tag={tag}");
        }

        put_actor_node(&store, "human:alice", &["actor", "human", "role:owner"]);
        assert_eq!(alice.is_owner_caller(), Ok(true));
        assert_eq!(bootstrap.is_owner_caller(), Ok(false));

        delete_actor_node(&store, "human:alice");
        assert_eq!(alice.is_owner_caller(), Ok(false));
        assert_eq!(bootstrap.is_owner_caller(), Ok(true));

        backend.set_node_override(
            "human:alice",
            Some(NodeOverride::Tombstone(vec![
                "actor".into(),
                "human".into(),
                "role:owner".into(),
            ])),
        );
        assert_eq!(alice.is_owner_caller(), Ok(false));
        backend.set_node_override("human:alice", None);

        // Post-query filter also ignores revoked and soft-deleted `role:owner` rows.
        let mut unfiltered: Vec<Node> = REVOKED_TAGS
            .iter()
            .enumerate()
            .map(|(i, tag)| make_node(&format!("human:rev-{i}"), &["role:owner", tag], false))
            .collect();
        unfiltered.push(make_node("human:gone", &["role:owner"], true));
        backend.set_extra_query_nodes(unfiltered);
        assert_eq!(bootstrap.is_owner_caller(), Ok(true));
        backend.set_extra_query_nodes(vec![make_node("human:active", &["role:owner"], false)]);
        assert_eq!(bootstrap.is_owner_caller(), Ok(false));
        backend.set_extra_query_nodes(Vec::new());

        backend.set_node_override(
            "human:alice",
            Some(NodeOverride::Err("node_get failed: fallback".into())),
        );
        let err = alice.is_owner_caller().unwrap_err();
        assert!(err.contains("node_get failed: fallback"), "err={err}");
        backend.set_node_override("human:alice", None);

        store.set_multi_user(true).unwrap();
        for tag in REVOKED_TAGS {
            put_actor_node(&store, "human:alice", &["actor", "human", "role:owner", tag]);
            assert_eq!(alice.is_owner_caller(), Ok(false), "multi_user fallback tag={tag}");
        }
        put_actor_node(&store, "human:alice", &["actor", "human", "role:owner"]);
        assert_eq!(alice.is_owner_caller(), Ok(true));
    }

    #[test]
    fn owner_caller_default_human_principal_case_insensitive_tenancy() {
        let modes = [
            None,
            Some(ProvenanceMode::SingleUser),
            Some(ProvenanceMode::MultiUser),
        ];

        for principal in [DEFAULT_HUMAN_PRINCIPAL, "human:OWNER"] {
            // 1. Populated `store_members` rejects default principal regardless of case, row,
            //    `config.owners`, or `role:owner` node.
            let (_backend, store) = CountingFaultBackend::new_store();
            ensure_store_members(&store);
            put_member(&store, "human:dana", "owner", "active");
            put_member(&store, principal, "owner", "active");
            put_actor_node(&store, principal, &["actor", "human", "role:owner"]);
            for mode in modes {
                for owners in [Vec::new(), vec![principal.to_string()]] {
                    let eng = engine(
                        &store,
                        KnowledgeConfig {
                            provenance_mode: mode,
                            owners: owners.clone(),
                            ..Default::default()
                        },
                        principal,
                    );
                    assert_eq!(
                        eng.is_owner_caller(),
                        Ok(false),
                        "populated principal={principal} mode={mode:?} owners={owners:?}"
                    );
                }
            }

            // 2. `ProvenanceMode::MultiUser` with `store:meta` unset, and
            // 3. `store:meta` `multi_user: true` (including `ProvenanceMode::SingleUser`).
            for empty_table in [false, true] {
                let (_backend, store) = CountingFaultBackend::new_store();
                if empty_table {
                    ensure_store_members(&store);
                }
                put_actor_node(&store, principal, &["actor", "human", "role:owner"]);
                for owners in [Vec::new(), vec![principal.to_string()]] {
                    let eng = engine(
                        &store,
                        KnowledgeConfig {
                            provenance_mode: Some(ProvenanceMode::MultiUser),
                            owners: owners.clone(),
                            ..Default::default()
                        },
                        principal,
                    );
                    assert_eq!(
                        eng.is_owner_caller(),
                        Ok(false),
                        "cfg_mu empty={empty_table} principal={principal} owners={owners:?}"
                    );
                }

                store.set_multi_user(true).unwrap();
                for mode in modes {
                    for owners in [Vec::new(), vec![principal.to_string()]] {
                        let eng = engine(
                            &store,
                            KnowledgeConfig {
                                provenance_mode: mode,
                                owners: owners.clone(),
                                ..Default::default()
                            },
                            principal,
                        );
                        assert_eq!(
                            eng.is_owner_caller(),
                            Ok(false),
                            "meta_mu empty={empty_table} principal={principal} mode={mode:?} owners={owners:?}"
                        );
                    }
                }
            }
        }

        // SingleUser parity (absent and empty `store_members`, `store:meta` unset).
        for empty_table in [false, true] {
            let (backend, store) = CountingFaultBackend::new_store();
            if empty_table {
                ensure_store_members(&store);
            }
            for mode in [None, Some(ProvenanceMode::SingleUser)] {
                let cfg_owner = engine(
                    &store,
                    KnowledgeConfig {
                        provenance_mode: mode,
                        owners: vec![DEFAULT_HUMAN_PRINCIPAL.into()],
                        ..Default::default()
                    },
                    DEFAULT_HUMAN_PRINCIPAL,
                );
                assert_eq!(
                    cfg_owner.is_owner_caller(),
                    Ok(true),
                    "single_user cfg empty={empty_table} mode={mode:?}"
                );
            }

            backend.reset_counts();
            let bootstrap = engine(&store, KnowledgeConfig::default(), DEFAULT_HUMAN_PRINCIPAL);
            assert_eq!(bootstrap.is_owner_caller(), Ok(true), "empty={empty_table}");
            let counts = backend.counts();
            assert_eq!(counts.store_meta_reads, 1, "empty={empty_table} counts={counts:?}");
            assert_eq!(counts.ensure_table_calls, 0, "empty={empty_table} counts={counts:?}");

            let upper_bootstrap = engine(&store, KnowledgeConfig::default(), "human:OWNER");
            assert_eq!(upper_bootstrap.is_owner_caller(), Ok(false), "empty={empty_table}");

            // Revoked `human:owner` is denied even under SingleUser `config.owners`.
            put_actor_node(&store, DEFAULT_HUMAN_PRINCIPAL, &["human", "rbac:denied"]);
            let cfg_owner = engine(
                &store,
                KnowledgeConfig {
                    provenance_mode: Some(ProvenanceMode::SingleUser),
                    owners: vec![DEFAULT_HUMAN_PRINCIPAL.into()],
                    ..Default::default()
                },
                DEFAULT_HUMAN_PRINCIPAL,
            );
            assert_eq!(cfg_owner.is_owner_caller(), Ok(false), "empty={empty_table}");

            // `store:meta` read error propagates before any `caller_node` revocation shortcut.
            for principal in [DEFAULT_HUMAN_PRINCIPAL, "human:OWNER"] {
                put_actor_node(&store, principal, &["human", "role:owner", "disabled"]);
                backend.set_node_override(
                    STORE_META_NODE_ID,
                    Some(NodeOverride::Err("store:meta read failed".into())),
                );
                for cfg in [
                    KnowledgeConfig::default(),
                    KnowledgeConfig {
                        provenance_mode: Some(ProvenanceMode::SingleUser),
                        owners: vec![principal.into()],
                        ..Default::default()
                    },
                ] {
                    let err = engine(&store, cfg, principal).is_owner_caller().unwrap_err();
                    assert!(
                        err.contains("store:meta read failed"),
                        "empty={empty_table} principal={principal} err={err}"
                    );
                }
                backend.set_node_override(STORE_META_NODE_ID, None);
            }
        }
    }

    #[test]
    fn owner_caller_empty_and_absent_roster_multi_user_read_bounds() {
        let zero = ReadCounts {
            total_reads: 0,
            table_reads: 0,
            store_meta_reads: 0,
            ensure_table_calls: 0,
        };
        let static_alice = KnowledgeConfig {
            owners: vec!["human:alice".into()],
            ..Default::default()
        };

        for empty_table in [false, true] {
            let (backend, store) = CountingFaultBackend::new_store();
            store.set_multi_user(true).unwrap();
            if empty_table {
                ensure_store_members(&store);
            }
            put_actor_node(&store, "human:alice", &["human", "role:owner"]);
            put_actor_node(&store, "human:bob", &["human"]);
            let expected_table_reads = if empty_table { 2 } else { 1 };

            backend.reset_counts();
            assert_eq!(
                engine(&store, KnowledgeConfig::default(), "human:alice").is_owner_caller(),
                Ok(true)
            );
            assert_eq!(
                backend.counts(),
                ReadCounts {
                    total_reads: expected_table_reads + 1,
                    table_reads: expected_table_reads,
                    store_meta_reads: 0,
                    ensure_table_calls: 0,
                },
                "empty_table={empty_table}"
            );

            backend.reset_counts();
            assert_eq!(
                engine(&store, KnowledgeConfig::default(), "human:bob").is_owner_caller(),
                Ok(false)
            );
            assert_eq!(
                backend.counts(),
                ReadCounts {
                    total_reads: expected_table_reads + 1,
                    table_reads: expected_table_reads,
                    store_meta_reads: 0,
                    ensure_table_calls: 0,
                },
                "empty_table={empty_table}"
            );

            backend.reset_counts();
            assert_eq!(
                engine(&store, static_alice.clone(), "human:alice").is_owner_caller(),
                Ok(true)
            );
            assert_eq!(
                backend.counts(),
                ReadCounts {
                    total_reads: expected_table_reads + 1,
                    table_reads: expected_table_reads,
                    store_meta_reads: 0,
                    ensure_table_calls: 0,
                },
                "empty_table={empty_table}"
            );

            backend.reset_counts();
            assert_eq!(
                engine(&store, static_alice.clone(), "human:bob").is_owner_caller(),
                Ok(false)
            );
            assert_eq!(
                backend.counts(),
                ReadCounts {
                    total_reads: expected_table_reads,
                    table_reads: expected_table_reads,
                    store_meta_reads: 0,
                    ensure_table_calls: 0,
                },
                "empty_table={empty_table}"
            );

            // Non-human callers perform zero Store reads even when backend faults are armed.
            backend.set_table_get_err(Some("must not read"));
            backend.set_table_query_err(Some("must not read"));
            backend.set_node_override(
                STORE_META_NODE_ID,
                Some(NodeOverride::Err("must not read".into())),
            );
            for caller in [
                Caller::agent("lead").unwrap(),
                Caller::agent("alice--w1").unwrap(),
                Caller::store(),
                Caller::raw("HUMAN:owner"),
            ] {
                for cfg in [KnowledgeConfig::default(), static_alice.clone()] {
                    backend.reset_counts();
                    let eng = KnowledgeEngine::with_caller(store.clone(), cfg, caller.clone());
                    assert_eq!(eng.is_owner_caller(), Ok(false), "caller={}", caller.principal);
                    assert_eq!(backend.counts(), zero, "caller={}", caller.principal);
                }
            }
        }

        // Populated `store_members` also performs zero `store:meta` reads and zero DDL.
        let (backend, store) = CountingFaultBackend::new_store();
        store.set_multi_user(true).unwrap();
        ensure_store_members(&store);
        put_member(&store, "human:alice", "owner", "active");
        put_member(&store, "human:bob", "member", "active");

        backend.reset_counts();
        assert_eq!(
            engine(&store, KnowledgeConfig::default(), "human:alice").is_owner_caller(),
            Ok(true)
        );
        assert_eq!(
            backend.counts(),
            ReadCounts {
                total_reads: 2,
                table_reads: 1,
                store_meta_reads: 0,
                ensure_table_calls: 0,
            }
        );

        backend.reset_counts();
        assert_eq!(
            engine(&store, KnowledgeConfig::default(), "human:bob").is_owner_caller(),
            Ok(false)
        );
        assert_eq!(
            backend.counts(),
            ReadCounts {
                total_reads: 1,
                table_reads: 1,
                store_meta_reads: 0,
                ensure_table_calls: 0,
            }
        );

        for caller in [Caller::agent("lead").unwrap(), Caller::store()] {
            backend.reset_counts();
            let eng = KnowledgeEngine::with_caller(
                store.clone(),
                KnowledgeConfig::default(),
                caller.clone(),
            );
            assert_eq!(eng.is_owner_caller(), Ok(false), "caller={}", caller.principal);
            assert_eq!(backend.counts(), zero, "caller={}", caller.principal);
        }
    }
}

#[tokio::test]
async fn knowledge_write_tools_strip_privileged_tags_for_untainted_and_tainted_callers() {
    use impromptu_core::tool::{ContextToolExt, ToolAuthState, ToolInvocation};
    use impromptu_core::{CancellationToken, EventQueue};
    use impromptu_knowledge::KB_CANDIDATE_TAG;

    let forged_tags = json!([
        "permanent",
        "  PeRmAnEnT\t",
        "-permanent-",
        "status:permanent",
        " STATUS:PERMANENT ",
        "-status:permanent-",
        "provenance:owner-approved:msg-1",
        "  PROVENANCE:Owner-Approved:msg-2\n",
        "--provenance:owner-approved:msg-3",
        "provenance:provisional",
        "evidence:sess-a",
        "\tEVIDENCE:sess-b ",
        "-evidence:sess-c-",
        "artifact_version",
        "kb:lessons",
        "arch",
    ]);

    let has_privileged = |tags: &[String]| {
        tags.iter().any(|t| {
            matches!(t.as_str(), "permanent" | "status:permanent" | "artifact_version")
                || t.starts_with("provenance:")
                || t.starts_with("evidence:")
        })
    };

    // Untainted agent AND untainted human owner callers both have privileged tags stripped.
    for (principal, cfg) in [
        ("agent:worker1", KnowledgeConfig::default()),
        (
            "human:alice",
            KnowledgeConfig {
                owners: vec!["human:alice".into()],
                ..Default::default()
            },
        ),
    ] {
        let store = Arc::new(in_memory_store());
        let plugin = Knowledge::with_caller(
            store.clone(),
            cfg,
            Caller::from_external(principal).unwrap(),
        );
        let mut ctx = Context::default();
        plugin.register(&mut ctx).unwrap();
        let q = EventQueue::default();
        let stop = CancellationToken::new();

        let created_out = ctx
            .invoke_tool_checked(
                ToolInvocation {
                    id: "c1".into(),
                    name: "knowledge_create".into(),
                    args: json!({
                        "kind": "decision",
                        "title": "Decision with forged tags",
                        "tags": forged_tags,
                    }),
                },
                1,
                &q,
                &stop,
            )
            .await
            .unwrap();
        let created: KnowledgeRecord =
            serde_json::from_str(&created_out.output.expect(principal)).unwrap();
        assert_eq!(created.header.tags, vec![KB_CANDIDATE_TAG, "arch"], "{principal}");
        assert!(created.header.expires_at_ms.is_some(), "{principal} must stay provisional");
        let node = store.node_get(&created.header.id).unwrap().unwrap();
        assert!(!has_privileged(&node.tags), "{principal}: {:?}", node.tags);
        assert!(!node.has_tag("kb:lessons") && node.has_tag(KB_CANDIDATE_TAG));

        let updated_out = ctx
            .invoke_tool_checked(
                ToolInvocation {
                    id: "c2".into(),
                    name: "knowledge_update".into(),
                    args: json!({
                        "id": created.header.id,
                        "expected_version": created.header.version,
                        "tags": forged_tags,
                    }),
                },
                1,
                &q,
                &stop,
            )
            .await
            .unwrap();
        let updated: KnowledgeRecord =
            serde_json::from_str(&updated_out.output.expect(principal)).unwrap();
        assert_eq!(updated.header.tags, vec![KB_CANDIDATE_TAG, "arch"], "{principal}");
        assert!(updated.header.expires_at_ms.is_some(), "{principal} must stay provisional");
        let node_v2 = store.node_get(&created.header.id).unwrap().unwrap();
        assert!(!has_privileged(&node_v2.tags), "{principal}: {:?}", node_v2.tags);

        for bad_vis in ["-visibility:evil-", "-visibility:owner-only-", "-visibility:owner_only-"] {
            let bad = ctx
                .invoke_tool_checked(
                    ToolInvocation {
                        id: "c-vis".into(),
                        name: "knowledge_create".into(),
                        args: json!({
                            "title": "Bad visibility",
                            "tags": [bad_vis],
                        }),
                    },
                    1,
                    &q,
                    &stop,
                )
                .await
                .unwrap();
            assert!(
                bad.output.unwrap_err().contains("invalid visibility tag"),
                "{principal} {bad_vis}"
            );
        }

        // Tainted caller: blocked by the TwoWay taint gate, and even a direct Func invocation with
        // a tainted Context still strips all privileged tags.
        ctx.set_tool_auth_state(ToolAuthState { tainted: true, ..ctx.tool_auth_state() });
        let blocked_create = ctx
            .invoke_tool_checked(
                ToolInvocation {
                    id: "c-taint-1".into(),
                    name: "knowledge_create".into(),
                    args: json!({ "title": "Tainted", "tags": forged_tags }),
                },
                1,
                &q,
                &stop,
            )
            .await
            .unwrap();
        assert!(blocked_create.output.unwrap_err().contains("tainted"), "{principal}");
        let blocked_update = ctx
            .invoke_tool_checked(
                ToolInvocation {
                    id: "c-taint-2".into(),
                    name: "knowledge_update".into(),
                    args: json!({ "id": created.header.id, "tags": forged_tags }),
                },
                1,
                &q,
                &stop,
            )
            .await
            .unwrap();
        assert!(blocked_update.output.unwrap_err().contains("tainted"), "{principal}");

        let snap = Arc::new(ctx.clone());
        let create_fn = ctx.funcs.iter().find(|f| f.name == "knowledge_create").unwrap().clone();
        let direct_create = create_fn
            .invoke(
                Input::new(
                    "knowledge_create",
                    Event::new(
                        "tool.invoke",
                        json!({
                            "kind": "doc",
                            "title": "Direct tainted create",
                            "tags": forged_tags,
                        }),
                    ),
                    1,
                )
                .with_ctx(Arc::clone(&snap)),
                None,
            )
            .await
            .unwrap();
        let dc_rec: KnowledgeRecord = serde_json::from_value(direct_create.value).unwrap();
        assert_eq!(dc_rec.header.tags, vec![KB_CANDIDATE_TAG, "arch"], "{principal}");
        assert!(!has_privileged(&store.node_get(&dc_rec.header.id).unwrap().unwrap().tags));

        let update_fn = ctx.funcs.iter().find(|f| f.name == "knowledge_update").unwrap().clone();
        let direct_update = update_fn
            .invoke(
                Input::new(
                    "knowledge_update",
                    Event::new(
                        "tool.invoke",
                        json!({
                            "id": dc_rec.header.id,
                            "tags": forged_tags,
                        }),
                    ),
                    1,
                )
                .with_ctx(snap),
                None,
            )
            .await
            .unwrap();
        let du_rec: KnowledgeRecord = serde_json::from_value(direct_update.value).unwrap();
        assert_eq!(du_rec.header.tags, vec![KB_CANDIDATE_TAG, "arch"], "{principal}");
        assert!(!has_privileged(&store.node_get(&dc_rec.header.id).unwrap().unwrap().tags));
    }
}
