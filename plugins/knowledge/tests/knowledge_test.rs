use impromptu_core::{Context, Event, Input, Plugin};
use impromptu_turn::TurnState as State;
use impromptu_knowledge::{
    CreateKnowledgeReq, DeleteKnowledgeReq, Knowledge, KnowledgeConfig, KnowledgeEngine,
    KnowledgeLinks, KnowledgeRecord, ReadKnowledgeReq, SearchKnowledgeReq, UpdateKnowledgeReq,
    MAX_BODY_BYTES, MAX_DECISIONS_BUDGET_BYTES, MAX_DECISIONS_INJECTED, MAX_REVISIONS,
    MAX_SNIPPET_CHARS, STATE_INJECTED_DECISIONS,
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
    let eng = KnowledgeEngine::new(Arc::clone(&store), KnowledgeConfig::default());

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
    let eng = KnowledgeEngine::new(Arc::clone(&store), KnowledgeConfig::default());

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
    let writer2 = KnowledgeEngine::new(Arc::clone(&store), KnowledgeConfig::default());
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
    let eng = KnowledgeEngine::new(Arc::clone(&store), KnowledgeConfig::default());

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
    let eng = KnowledgeEngine::new(Arc::clone(&store), KnowledgeConfig::default());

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
    let eng = KnowledgeEngine::new(Arc::clone(&store), KnowledgeConfig::default());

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
        Arc::clone(&store),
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
    let eng = KnowledgeEngine::new(Arc::clone(&store), KnowledgeConfig::default());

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

    // Provision `human:alice` with `role:owner` (and `human:bob` without).
    store
        .node_put(
            &alice,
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
