//! Integration & Chrome CDP tests for versioned Store-backed Artifacts (`/api/artifacts`)
//! and the collapsible Aux Pane (`ui/widgets/aux/`).

#[allow(
    dead_code,
    unused_imports,
    clippy::await_holding_lock,
    clippy::collapsible_if,
    clippy::needless_return,
    clippy::redundant_closure,
    clippy::too_many_arguments,
    clippy::type_complexity,
    clippy::unnecessary_unwrap
)]
mod common;

use agent_test_common::http::raw_http;
use common::*;
use serde_json::{json, Value};

#[tokio::test]
async fn artifacts_crud_versioning_blob_linking_and_cas_conflict() {
    let (u, _db, _store) = Ui::start_seeded("aux_artifacts_api.db", |_, _| {}, |c| c).await;

    // 1. Upload a content-addressed blob first via existing /api/blobs.
    let blob_resp = raw_http(
        u.addr,
        "POST",
        "/api/blobs?filename=notes.txt",
        &[("content-type", "text/plain")],
        Some("benchmark raw csv payload"),
    )
    .await;
    assert_eq!(blob_resp.status, 201, "blob upload failed: {}", blob_resp.body());
    let blob_json: Value = serde_json::from_str(blob_resp.body()).unwrap();
    let blob_id = blob_json["id"].as_str().unwrap().to_string();
    assert_eq!(blob_id.len(), 64);

    // 2. Reject invalid kind, invalid format, and missing blob reference.
    let bad_kind = raw_http(
        u.addr,
        "POST",
        "/api/artifacts",
        &[("content-type", "application/json")],
        Some(r#"{"kind":"script","title":"Nope","body":"x"}"#),
    )
    .await;
    assert_eq!(bad_kind.status, 400);

    let bad_blob_body =
        format!(r#"{{"kind":"doc","title":"Missing Blob","blob_id":"{}"}}"#, "f".repeat(64));
    let bad_blob = raw_http(
        u.addr,
        "POST",
        "/api/artifacts",
        &[("content-type", "application/json")],
        Some(&bad_blob_body),
    )
    .await;
    assert_eq!(bad_blob.status, 400);

    // 3. Publish v1 Markdown artifact linked to the uploaded blob.
    let create_payload = json!({
        "kind": "report",
        "format": "markdown",
        "title": "Latency Benchmark Report",
        "summary": "Initial v1 measurements",
        "body": "# Latency v1\n- p50: **12ms**\n- p99: **48ms**",
        "blob_id": blob_id,
        "tags": ["Perf", "Release"],
        "author": "worker19"
    })
    .to_string();
    let created = raw_http(
        u.addr,
        "POST",
        "/api/artifacts",
        &[("content-type", "application/json")],
        Some(&create_payload),
    )
    .await;
    assert_eq!(created.status, 201, "artifact create failed: {}", created.body());
    let v1: Value = serde_json::from_str(created.body()).unwrap();
    let art_id = v1["id"].as_str().unwrap().to_string();
    assert!(art_id.starts_with("art-"), "expected art-* id, got {art_id}");
    assert_eq!(v1["version"], 1);
    assert_eq!(v1["blob_id"], blob_id);

    // 4. Bump to v2 via PATCH with expected_version=1.
    let patch_v2 = json!({
        "summary": "Improved v2 after cache warmup",
        "body": "# Latency v2\n- p50: **6ms**\n- p99: **19ms**",
        "expected_version": 1
    })
    .to_string();
    let patched = raw_http(
        u.addr,
        "PATCH",
        &format!("/api/artifacts/{art_id}"),
        &[("content-type", "application/json")],
        Some(&patch_v2),
    )
    .await;
    assert_eq!(patched.status, 200, "artifact patch failed: {}", patched.body());
    let v2: Value = serde_json::from_str(patched.body()).unwrap();
    assert_eq!(v2["version"], 2);
    assert_eq!(v2["versions"].as_array().unwrap().len(), 2);

    // 5. Stale expected_version=1 must return 409 Conflict.
    let conflict = raw_http(
        u.addr,
        "PATCH",
        &format!("/api/artifacts/{art_id}"),
        &[("content-type", "application/json")],
        Some(r#"{"summary":"stale","expected_version":1}"#),
    )
    .await;
    assert_eq!(conflict.status, 409, "expected 409 conflict: {}", conflict.body());

    // 6. Fetch historical v1 vs latest v2.
    let got_v1 = raw_http(u.addr, "GET", &format!("/api/artifacts/{art_id}?version=1"), &[], None).await;
    assert_eq!(got_v1.status, 200);
    let got_v1_j: Value = serde_json::from_str(got_v1.body()).unwrap();
    assert_eq!(got_v1_j["version"], 1);
    assert_eq!(got_v1_j["latest_version"], 2);
    assert!(got_v1_j["body"].as_str().unwrap().contains("Latency v1"));

    let got_latest = raw_http(u.addr, "GET", &format!("/api/artifacts/{art_id}"), &[], None).await;
    assert_eq!(got_latest.status, 200);
    let got_latest_j: Value = serde_json::from_str(got_latest.body()).unwrap();
    assert_eq!(got_latest_j["version"], 2);
    assert!(got_latest_j["body"].as_str().unwrap().contains("Latency v2"));

    // 7. Filter by kind & query substring.
    let listed = raw_http(u.addr, "GET", "/api/artifacts?kind=report&q=latency&tag=perf", &[], None).await;
    assert_eq!(listed.status, 200);
    let listed_j: Value = serde_json::from_str(listed.body()).unwrap();
    assert_eq!(listed_j["count"], 1);
    assert_eq!(listed_j["items"][0]["id"], art_id);

    // 8. Delete artifact and confirm 404 thereafter.
    let del = raw_http(u.addr, "DELETE", &format!("/api/artifacts/{art_id}"), &[], None).await;
    assert_eq!(del.status, 200);
    let gone = raw_http(u.addr, "GET", &format!("/api/artifacts/{art_id}"), &[], None).await;
    assert_eq!(gone.status, 404);

    u.end().await;
}

#[tokio::test]
async fn http_commit_and_artifacts_reject_reserved_store_principal_with_403() {
    let (u, _db, store) =
        Ui::start_seeded("http_store_principal_guard.db", |_, _| {}, |c| c).await;

    // 1. `POST /api/commit` claiming reserved `"store"` (or spoofing another principal) returns 403.
    for payload in [
        json!({
            "ops": [{
                "PutNode": {
                    "id": "state:swarm:pwn",
                    "tags": ["state"],
                    "owner": "store",
                    "body": { "pwn": true }
                }
            }]
        }),
        json!({
            "ops": [{
                "PutNode": {
                    "id": "agent:mallory",
                    "tags": ["agent", "role:owner"],
                    "owner": "store",
                    "body": { "display_name": "mallory" }
                }
            }]
        }),
        json!({
            "ops": [{
                "EmitEvent": {
                    "kind": "audit.forged",
                    "actor": "store",
                    "target": "*",
                    "payload": {}
                }
            }]
        }),
        json!({
            "ops": [{
                "PutNode": {
                    "id": "spoofed-node",
                    "tags": ["note"],
                    "owner": "agent:victim",
                    "body": { "title": "spoof" }
                }
            }]
        }),
        json!({
            "ops": [{
                "PutNode": {
                    "id": "spoofed-human",
                    "tags": ["note"],
                    "owner": "human:other",
                    "body": { "title": "spoof" }
                }
            }]
        }),
    ] {
        let body = payload.to_string();
        let resp = raw_http(
            u.addr,
            "POST",
            "/api/commit",
            &[("content-type", "application/json")],
            Some(&body),
        )
        .await;
        assert_eq!(resp.status, 403, "payload={body} resp={}", resp.body());
    }
    assert!(store.node_get("state:swarm:pwn").unwrap().is_none());
    assert!(store.node_get("agent:mallory").unwrap().is_none());
    assert!(store.node_get("spoofed-node").unwrap().is_none());
    assert!(store.node_get("spoofed-human").unwrap().is_none());

    // Legitimate UI commit binds to `human:owner`.
    let ok_commit = raw_http(
        u.addr,
        "POST",
        "/api/commit",
        &[("content-type", "application/json")],
        Some(
            &json!({"ops": [{"PutNode": {"id": "legit-note", "tags": ["note"], "body": {"ok": true}}}]})
                .to_string(),
        ),
    )
    .await;
    assert_eq!(ok_commit.status, 200, "legit commit failed: {}", ok_commit.body());
    assert_eq!(store.node_get("legit-note").unwrap().unwrap().owner, "human:owner");

    // 2. `POST /api/artifacts` and `PATCH /api/artifacts/{id}` claiming `author: "store"` return 403.
    let bad_art = raw_http(
        u.addr,
        "POST",
        "/api/artifacts",
        &[("content-type", "application/json")],
        Some(
            &json!({
                "kind": "doc",
                "title": "Forged",
                "summary": "Should be rejected",
                "body": "nope",
                "author": "store"
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(bad_art.status, 403, "expected 403 for author=store, got {}", bad_art.body());

    let good_art = raw_http(
        u.addr,
        "POST",
        "/api/artifacts",
        &[("content-type", "application/json")],
        Some(
            &json!({
                "kind": "doc",
                "title": "Valid",
                "summary": "Created as human:owner",
                "body": "hello",
                "author": "worker1"
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(good_art.status, 201, "good artifact failed: {}", good_art.body());
    let art_id = serde_json::from_str::<Value>(good_art.body()).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(store.node_get(&art_id).unwrap().unwrap().owner, "human:owner");

    let bad_patch = raw_http(
        u.addr,
        "PATCH",
        &format!("/api/artifacts/{art_id}"),
        &[("content-type", "application/json")],
        Some(&json!({"summary": "forged", "author": "store", "expected_version": 1}).to_string()),
    )
    .await;
    assert_eq!(bad_patch.status, 403, "expected 403 on PATCH author=store: {}", bad_patch.body());

    u.end().await;
}

#[tokio::test]
async fn blobs_persist_to_disk_without_sqlite_tables_and_migrate_legacy_rows() {
    use base64::engine::general_purpose::STANDARD as B64;
    use base64::Engine as _;
    use impromptu_services::blobs::{
        blob_node_id, blob_rel_path, sha256_hex, LegacyUiBlob, LegacyUiBlobB64, BLOB_REF_TAG,
    };
    use impromptu_store::human_caller;

    let legacy_b64_bytes = b"legacy-b64-image-bytes".to_vec();
    let legacy_b64_id = sha256_hex(&legacy_b64_bytes);
    let legacy_bin_bytes = b"legacy-raw-bin-bytes".to_vec();
    let legacy_bin_id = sha256_hex(&legacy_bin_bytes);

    let (u, db, store) = Ui::start_seeded(
        "aux_blobs_disk.db",
        |s, _| {
            let caller = human_caller();
            s.table_put(
                &caller,
                &LegacyUiBlobB64 {
                    id: legacy_b64_id.clone(),
                    mime_type: "image/png".into(),
                    filename: "old.png".into(),
                    data_b64: B64.encode(&legacy_b64_bytes),
                    size_bytes: legacy_b64_bytes.len() as i64,
                    created_ms: 1_700_000_000_001,
                },
                None,
                true,
            )
            .unwrap();
            s.table_put(
                &caller,
                &LegacyUiBlob {
                    id: legacy_bin_id.clone(),
                    mime_type: "application/octet-stream".into(),
                    filename: "old.bin".into(),
                    data: legacy_bin_bytes.clone(),
                    size_bytes: legacy_bin_bytes.len() as i64,
                    created_ms: 1_700_000_000_002,
                },
                None,
                true,
            )
            .unwrap();
        },
        |c| c,
    )
    .await;

    let state_dir = db.parent().expect("db has parent state_dir");

    // 1. Startup automatically exported legacy `ui_blobs*` rows to `<state_dir>/blobs/<sha256>` +
    //    `blob_ref` pointer nodes and cleared legacy inline rows.
    assert!(store.try_table_list::<LegacyUiBlobB64>().unwrap().is_empty());
    assert!(store.try_table_list::<LegacyUiBlob>().unwrap().is_empty());
    assert_eq!(
        std::fs::read(state_dir.join(blob_rel_path(&legacy_b64_id))).unwrap(),
        legacy_b64_bytes
    );
    assert_eq!(
        std::fs::read(state_dir.join(blob_rel_path(&legacy_bin_id))).unwrap(),
        legacy_bin_bytes
    );
    let leg_node = store.node_get(&blob_node_id(&legacy_b64_id)).unwrap().unwrap();
    assert!(leg_node.tags.iter().any(|t| t == BLOB_REF_TAG));
    assert_eq!(leg_node.body["path"], blob_rel_path(&legacy_b64_id));

    let get_leg = raw_http(u.addr, "GET", &format!("/api/blobs/{legacy_b64_id}"), &[], None).await;
    assert_eq!(get_leg.status, 200);
    assert_eq!(get_leg.bytes.as_slice(), legacy_b64_bytes.as_slice());

    // 2. Fresh `POST /api/blobs` persists strictly to `<state_dir>/blobs/<sha256>` + `blob_ref`
    //    pointer node without writing any `ui_blobs*` SQLite rows.
    let fresh_payload = "fresh-disk-backed-blob-payload";
    let fresh_id = sha256_hex(fresh_payload.as_bytes());
    let up = raw_http(
        u.addr,
        "POST",
        "/api/blobs?filename=fresh.txt",
        &[("content-type", "text/plain")],
        Some(fresh_payload),
    )
    .await;
    assert_eq!(up.status, 201, "upload failed: {}", up.body());
    assert_eq!(
        std::fs::read(state_dir.join(blob_rel_path(&fresh_id))).unwrap(),
        fresh_payload.as_bytes()
    );
    assert!(store.try_table_list::<LegacyUiBlobB64>().unwrap().is_empty());
    assert!(store.try_table_list::<LegacyUiBlob>().unwrap().is_empty());
    let fresh_node = store.node_get(&blob_node_id(&fresh_id)).unwrap().unwrap();
    assert_eq!(fresh_node.body["path"], blob_rel_path(&fresh_id));

    let get_fresh = raw_http(u.addr, "GET", &format!("/api/blobs/{fresh_id}"), &[], None).await;
    assert_eq!(get_fresh.status, 200);
    assert_eq!(get_fresh.bytes.as_slice(), fresh_payload.as_bytes());

    // 3. `GET /api/state` must NOT leak internal `blob_ref` (`blob:*`) pointer nodes.
    let state_resp = raw_http(u.addr, "GET", "/api/state", &[], None).await;
    assert_eq!(state_resp.status, 200);
    let state_json: Value = serde_json::from_str(state_resp.body()).unwrap();
    let state_nodes = state_json["nodes"].as_array().expect("state.nodes array");
    assert!(
        !state_nodes.iter().any(|n| {
            n["id"].as_str().is_some_and(|id| id.starts_with("blob:"))
                || n["tags"]
                    .as_array()
                    .is_some_and(|tags| tags.iter().any(|t| t.as_str() == Some("blob_ref")))
        }),
        "GET /api/state leaked blob_ref pointer node: {state_nodes:?}"
    );

    u.end().await;
}
