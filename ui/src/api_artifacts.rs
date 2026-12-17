//! Store-backed versioned Artifacts API (`GET/POST /api/artifacts`,
//! `GET/PATCH/DELETE /api/artifacts/{id}`) linked to content-addressed `UiBlob`s.
//!
//! Each artifact consists of a header node (`kind = "artifact"`, ID `art-*`) and immutable
//! sibling revision nodes (`kind = "artifact_version"`, ID `art-*:vN`) committed atomically
//! inside the same `Store::commit` transaction so readers never observe torn versions.

use crate::api::run_json_for_store;
use crate::api_blobs::validate_blob_id;
use crate::multistore::extract_store_id_param;
use crate::server::{parse_req_json, ApiErr, AppState};
use axum::body::Bytes;
use axum::extract::{Path as AxumPath, Query, State};
use axum::http::StatusCode;
use axum::response::Response;
use impromptu_services::blobs::blob_exists_in_store;
use impromptu_store::backend::next_node_id;
use impromptu_store::{
    epoch_now_ms, human_caller, CommitOp, Node, NodeQuery, Precondition, Store,
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashMap;

pub(crate) const ARTIFACT_NODE_KIND: &str = "artifact";
pub(crate) const ARTIFACT_VERSION_NODE_KIND: &str = "artifact_version";
const MAX_TITLE_CHARS: usize = 240;
const MAX_SUMMARY_CHARS: usize = 2_048;
const MAX_BODY_BYTES: usize = 512 * 1024;
const MAX_TAGS: usize = 24;
const MAX_TAG_CHARS: usize = 64;
const MAX_LIST_LIMIT: usize = 200;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ArtifactKind {
    Doc,
    Report,
    Plot,
    Dataset,
    Snapshot,
    Decision,
    Runbook,
    Note,
    Artifact,
}

impl ArtifactKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::Doc => "doc",
            Self::Report => "report",
            Self::Plot => "plot",
            Self::Dataset => "dataset",
            Self::Snapshot => "snapshot",
            Self::Decision => "decision",
            Self::Runbook => "runbook",
            Self::Note => "note",
            Self::Artifact => "artifact",
        }
    }

    fn parse(raw: &str) -> Result<Self, ApiErr> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "doc" => Ok(Self::Doc),
            "report" => Ok(Self::Report),
            "plot" => Ok(Self::Plot),
            "dataset" => Ok(Self::Dataset),
            "snapshot" => Ok(Self::Snapshot),
            "decision" => Ok(Self::Decision),
            "runbook" => Ok(Self::Runbook),
            "note" => Ok(Self::Note),
            "artifact" => Ok(Self::Artifact),
            other => Err(ApiErr::bad(format!(
                "invalid artifact kind '{other}' (expected doc, report, plot, dataset, snapshot, decision, runbook, note, or artifact)"
            ))),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ArtifactFormat {
    Markdown,
    PlotJson,
    Html,
    Json,
    Text,
}

impl ArtifactFormat {
    fn as_str(self) -> &'static str {
        match self {
            Self::Markdown => "markdown",
            Self::PlotJson => "plot-json",
            Self::Html => "html",
            Self::Json => "json",
            Self::Text => "text",
        }
    }

    fn parse(raw: &str) -> Result<Self, ApiErr> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "markdown" | "md" => Ok(Self::Markdown),
            "plot-json" | "plot" => Ok(Self::PlotJson),
            "html" => Ok(Self::Html),
            "json" => Ok(Self::Json),
            "text" | "plain" => Ok(Self::Text),
            other => Err(ApiErr::bad(format!(
                "invalid artifact format '{other}' (expected markdown, plot-json, html, json, or text)"
            ))),
        }
    }

    fn default_for(kind: ArtifactKind) -> Self {
        match kind {
            ArtifactKind::Plot => Self::PlotJson,
            ArtifactKind::Dataset | ArtifactKind::Snapshot => Self::Json,
            _ => Self::Markdown,
        }
    }
}

#[derive(Debug, Deserialize, Default)]
struct CreateArtifactReq {
    kind: Option<String>,
    format: Option<String>,
    title: String,
    #[serde(default)]
    summary: String,
    #[serde(default)]
    body: Option<Value>,
    #[serde(default)]
    blob_id: Option<String>,
    #[serde(default)]
    author: Option<String>,
    #[serde(default)]
    tags: Vec<String>,
    #[serde(default)]
    links: Option<Value>,
}

#[derive(Debug, Deserialize, Default)]
struct PatchArtifactReq {
    kind: Option<String>,
    format: Option<String>,
    title: Option<String>,
    summary: Option<String>,
    body: Option<Value>,
    blob_id: Option<String>,
    author: Option<String>,
    tags: Option<Vec<String>>,
    links: Option<Value>,
    expected_version: Option<u64>,
}

fn version_node_id(id: &str, version: u64) -> String {
    format!("{id}:v{version}")
}

fn validate_artifact_id(raw: &str) -> Result<String, ApiErr> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > 64
        || !trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err(ApiErr::bad("invalid artifact id"));
    }
    Ok(trimmed.to_string())
}

fn clean_title(raw: &str) -> Result<String, ApiErr> {
    let t = raw.trim();
    if t.is_empty() {
        return Err(ApiErr::bad("artifact title is required"));
    }
    if t.chars().count() > MAX_TITLE_CHARS {
        return Err(ApiErr::bad(format!("artifact title exceeds {MAX_TITLE_CHARS} characters")));
    }
    Ok(t.to_string())
}

fn clean_summary(raw: &str) -> Result<String, ApiErr> {
    let s = raw.trim();
    if s.chars().count() > MAX_SUMMARY_CHARS {
        return Err(ApiErr::bad(format!(
            "artifact summary exceeds {MAX_SUMMARY_CHARS} characters"
        )));
    }
    Ok(s.to_string())
}

fn clean_body(raw: Option<Value>) -> Result<String, ApiErr> {
    let s = match raw {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(text)) => text,
        Some(other) => serde_json::to_string_pretty(&other)
            .map_err(|e| ApiErr::bad(format!("serialize artifact body: {e}")))?,
    };
    if s.len() > MAX_BODY_BYTES {
        return Err(ApiErr(
            StatusCode::PAYLOAD_TOO_LARGE,
            format!("artifact body exceeds {} KiB limit", MAX_BODY_BYTES / 1024),
        ));
    }
    Ok(s)
}

fn clean_tags(raw: Vec<String>) -> Vec<String> {
    let mut out = Vec::new();
    for tag in raw {
        let t = tag.trim();
        if t.is_empty() || t.chars().count() > MAX_TAG_CHARS {
            continue;
        }
        let lower = t.to_ascii_lowercase();
        if !out.contains(&lower) {
            out.push(lower);
            if out.len() >= MAX_TAGS {
                break;
            }
        }
    }
    out
}

fn clean_links(raw: Option<Value>) -> Value {
    match raw {
        Some(Value::Object(map)) => Value::Object(map),
        _ => json!({}),
    }
}

fn verify_optional_blob(store: &Store, raw: Option<&str>) -> Result<String, ApiErr> {
    let Some(s) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(String::new());
    };
    let id = validate_blob_id(s)?;
    let exists = blob_exists_in_store(store, &id)
        .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    if !exists {
        return Err(ApiErr::bad(format!("referenced blob '{id}' not found")));
    }
    Ok(id)
}

fn header_from_node(node: &Node) -> Value {
    let b = &node.body;
    let version = b.get("artifact_version").and_then(Value::as_u64).unwrap_or(1);
    let blob_id = b.get("blob_id").and_then(Value::as_str).unwrap_or("").to_string();
    let blob_url = if blob_id.is_empty() {
        Value::Null
    } else {
        Value::String(format!("/api/blobs/{blob_id}"))
    };
    json!({
        "id": node.id,
        "kind": b.get("artifact_kind").and_then(Value::as_str).unwrap_or("artifact"),
        "format": b.get("format").and_then(Value::as_str).unwrap_or("markdown"),
        "title": b.get("title").and_then(Value::as_str).unwrap_or(&node.id),
        "summary": b.get("summary").and_then(Value::as_str).unwrap_or(""),
        "version": version,
        "node_version": node.version,
        "author": b.get("author").and_then(Value::as_str).unwrap_or(&node.owner),
        "tags": b.get("tags").cloned().unwrap_or_else(|| json!([])),
        "links": b.get("links").cloned().unwrap_or_else(|| json!({})),
        "blob_id": if blob_id.is_empty() { Value::Null } else { Value::String(blob_id) },
        "blob_url": blob_url,
        "created_ms": b.get("created_ms").and_then(Value::as_i64).unwrap_or(node.updated_at),
        "updated_ms": b.get("updated_ms").and_then(Value::as_i64).unwrap_or(node.updated_at),
    })
}

fn versions_meta_from_node(node: &Node) -> Vec<Value> {
    node.body
        .get("versions_meta")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
}

pub(crate) async fn handle_get_artifacts(
    State(s): State<AppState>,
    Query(q): Query<HashMap<String, String>>,
) -> Result<Response, ApiErr> {
    let sid = extract_store_id_param(&q, None)?;
    let kind_filter = q
        .get("kind")
        .map(|v| v.trim().to_ascii_lowercase())
        .filter(|v| !v.is_empty() && v != "all");
    let tag_filter = q
        .get("tag")
        .map(|v| v.trim().to_ascii_lowercase())
        .filter(|v| !v.is_empty());
    let query_filter = q
        .get("q")
        .map(|v| v.trim().to_ascii_lowercase())
        .filter(|v| !v.is_empty());
    let limit = q
        .get("limit")
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(100)
        .clamp(1, MAX_LIST_LIMIT);

    run_json_for_store(&s, sid.as_deref(), move |_, target| {
        let mut nodes = target
            .store
            .node_query(NodeQuery {
                tags: vec![ARTIFACT_NODE_KIND.into()],
                limit: Some(500),
                ..Default::default()
            })
            .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))?;
        nodes.sort_by(|a, b| b.updated_at.cmp(&a.updated_at).then_with(|| b.id.cmp(&a.id)));

        let mut items = Vec::new();
        for node in nodes {
            let hdr = header_from_node(&node);
            if let Some(ref kf) = kind_filter {
                if hdr["kind"].as_str().unwrap_or("") != kf.as_str() {
                    continue;
                }
            }
            if let Some(ref tf) = tag_filter {
                let has = hdr["tags"]
                    .as_array()
                    .is_some_and(|arr| arr.iter().any(|t| t.as_str() == Some(tf.as_str())));
                if !has {
                    continue;
                }
            }
            if let Some(ref qf) = query_filter {
                let hay = format!(
                    "{} {} {} {}",
                    hdr["id"].as_str().unwrap_or(""),
                    hdr["title"].as_str().unwrap_or(""),
                    hdr["summary"].as_str().unwrap_or(""),
                    hdr["tags"]
                        .as_array()
                        .map(|a| a.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(" "))
                        .unwrap_or_default()
                )
                .to_ascii_lowercase();
                if !hay.contains(qf.as_str()) {
                    continue;
                }
            }
            items.push(hdr);
            if items.len() >= limit {
                break;
            }
        }
        Ok((
            StatusCode::OK,
            json!({
                "ok": true,
                "store_id": target.store_id,
                "count": items.len(),
                "items": items,
            }),
        ))
    })
    .await
}

pub(crate) async fn handle_post_artifact(
    State(s): State<AppState>,
    Query(q): Query<HashMap<String, String>>,
    body: Bytes,
) -> Result<Response, ApiErr> {
    let val = parse_req_json(&body, "artifact")?;
    let sid = extract_store_id_param(&q, None)?;
    let req: CreateArtifactReq = serde_json::from_value(val)
        .map_err(|e| ApiErr::bad(format!("invalid artifact JSON: {e}")))?;

    let kind = match req.kind.as_deref() {
        Some(k) if !k.trim().is_empty() => ArtifactKind::parse(k)?,
        _ => ArtifactKind::Doc,
    };
    let format = match req.format.as_deref() {
        Some(f) if !f.trim().is_empty() => ArtifactFormat::parse(f)?,
        _ => ArtifactFormat::default_for(kind),
    };
    let title = clean_title(&req.title)?;
    let summary = clean_summary(&req.summary)?;
    let text_body = clean_body(req.body)?;
    let tags = clean_tags(req.tags);
    let links = clean_links(req.links);
    let author = req
        .author
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("human")
        .chars()
        .take(64)
        .collect::<String>();
    if impromptu_store::is_store_principal(&author) {
        return Err(ApiErr(
            StatusCode::FORBIDDEN,
            "permission denied: reserved principal 'store' is forbidden".into(),
        ));
    }
    let raw_blob = req.blob_id;

    run_json_for_store(&s, sid.as_deref(), move |_, target| {
        let blob_id = verify_optional_blob(&target.store, raw_blob.as_deref())?;
        let now = epoch_now_ms();
        let id = format!("art-{}", next_node_id(now));
        let rev_meta = json!({
            "version": 1_u64,
            "title": title,
            "summary": summary,
            "format": format.as_str(),
            "author": author,
            "created_ms": now,
        });
        let node_body = json!({
            "artifact_kind": kind.as_str(),
            "format": format.as_str(),
            "title": title,
            "summary": summary,
            "artifact_version": 1_u64,
            "author": author,
            "tags": tags,
            "links": links,
            "blob_id": blob_id,
            "created_ms": now,
            "updated_ms": now,
            "versions_meta": [rev_meta],
        });
        let rev_body = json!({
            "artifact_id": id,
            "version": 1_u64,
            "title": title,
            "summary": summary,
            "format": format.as_str(),
            "body": text_body,
            "blob_id": blob_id,
            "author": author,
            "created_ms": now,
        });
        // Single atomic Store commit for both header node and immutable v1 revision node,
        // authenticated as `human_caller()` (matching PATCH/DELETE; never from untrusted `author`).
        let caller = human_caller();
        target
            .store
            .commit_as(
                &caller,
                &[],
                &[
                    CommitOp::PutNode {
                        id: Some(id.clone()),
                        tags: vec![ARTIFACT_NODE_KIND.into()],
                        owner: caller.principal.clone(),
                        body: node_body,
                    },
                    CommitOp::PutNode {
                        id: Some(version_node_id(&id, 1)),
                        tags: vec![ARTIFACT_VERSION_NODE_KIND.into()],
                        owner: caller.principal.clone(),
                        body: rev_body,
                    },
                ],
            )
            .map_err(ApiErr::from)?;

        let node = target
            .store
            .node_get(&id)
            .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))?
            .ok_or_else(|| {
                ApiErr(StatusCode::INTERNAL_SERVER_ERROR, "artifact missing after write".into())
            })?;
        let mut resp = header_from_node(&node);
        if let Some(obj) = resp.as_object_mut() {
            obj.insert("ok".into(), Value::Bool(true));
            obj.insert("store_id".into(), Value::String(target.store_id));
            obj.insert("latest_version".into(), json!(1_u64));
            obj.insert("body".into(), Value::String(text_body));
            obj.insert("versions".into(), Value::Array(versions_meta_from_node(&node)));
        }
        Ok((StatusCode::CREATED, resp))
    })
    .await
}

pub(crate) async fn handle_get_artifact(
    State(s): State<AppState>,
    AxumPath(raw_id): AxumPath<String>,
    Query(q): Query<HashMap<String, String>>,
) -> Result<Response, ApiErr> {
    let id = validate_artifact_id(&raw_id)?;
    let sid = extract_store_id_param(&q, None)?;
    let requested_version = q.get("version").and_then(|v| v.parse::<u64>().ok());

    run_json_for_store(&s, sid.as_deref(), move |_, target| {
        let node = target
            .store
            .node_get(&id)
            .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))?
            .filter(|n| n.has_tag(ARTIFACT_NODE_KIND))
            .ok_or_else(|| ApiErr::not_found(format!("artifact '{id}' not found")))?;
        let latest_ver = node
            .body
            .get("artifact_version")
            .and_then(Value::as_u64)
            .unwrap_or(1);
        let want_ver = requested_version.unwrap_or(latest_ver);
        // O(1) direct point lookup on the immutable revision node (no list truncation).
        let rev_node = target
            .store
            .node_get(&version_node_id(&id, want_ver))
            .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))?
            .filter(|n| n.has_tag(ARTIFACT_VERSION_NODE_KIND))
            .ok_or_else(|| {
                ApiErr::not_found(format!("artifact '{id}' version {want_ver} not found"))
            })?;
        let rb = &rev_node.body;
        let rev_blob = rb.get("blob_id").and_then(Value::as_str).unwrap_or("");
        let mut resp = header_from_node(&node);
        if let Some(obj) = resp.as_object_mut() {
            obj.insert("ok".into(), Value::Bool(true));
            obj.insert("store_id".into(), Value::String(target.store_id));
            obj.insert("latest_version".into(), json!(latest_ver));
            obj.insert("version".into(), json!(want_ver));
            obj.insert(
                "title".into(),
                Value::String(rb.get("title").and_then(Value::as_str).unwrap_or(&id).to_string()),
            );
            obj.insert(
                "summary".into(),
                Value::String(rb.get("summary").and_then(Value::as_str).unwrap_or("").to_string()),
            );
            obj.insert(
                "format".into(),
                Value::String(
                    rb.get("format").and_then(Value::as_str).unwrap_or("markdown").to_string(),
                ),
            );
            obj.insert(
                "body".into(),
                Value::String(rb.get("body").and_then(Value::as_str).unwrap_or("").to_string()),
            );
            obj.insert(
                "blob_id".into(),
                if rev_blob.is_empty() {
                    Value::Null
                } else {
                    Value::String(rev_blob.to_string())
                },
            );
            obj.insert(
                "blob_url".into(),
                if rev_blob.is_empty() {
                    Value::Null
                } else {
                    Value::String(format!("/api/blobs/{rev_blob}"))
                },
            );
            obj.insert("versions".into(), Value::Array(versions_meta_from_node(&node)));
        }
        Ok((StatusCode::OK, resp))
    })
    .await
}

pub(crate) async fn handle_patch_artifact(
    State(s): State<AppState>,
    AxumPath(raw_id): AxumPath<String>,
    Query(q): Query<HashMap<String, String>>,
    body: Bytes,
) -> Result<Response, ApiErr> {
    let id = validate_artifact_id(&raw_id)?;
    let val = parse_req_json(&body, "artifact update")?;
    let sid = extract_store_id_param(&q, None)?;
    let req: PatchArtifactReq = serde_json::from_value(val)
        .map_err(|e| ApiErr::bad(format!("invalid artifact update JSON: {e}")))?;

    run_json_for_store(&s, sid.as_deref(), move |_, target| {
        let node = target
            .store
            .node_get(&id)
            .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))?
            .filter(|n| n.has_tag(ARTIFACT_NODE_KIND))
            .ok_or_else(|| ApiErr::not_found(format!("artifact '{id}' not found")))?;
        let cur_ver = node
            .body
            .get("artifact_version")
            .and_then(Value::as_u64)
            .unwrap_or(1);
        if let Some(exp) = req.expected_version {
            if exp != cur_ver {
                return Err(ApiErr(
                    StatusCode::CONFLICT,
                    format!(
                        "artifact '{id}' version conflict: expected v{exp}, current is v{cur_ver}"
                    ),
                ));
            }
        }
        let prev_rev = target
            .store
            .node_get(&version_node_id(&id, cur_ver))
            .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))?;

        let cur_kind = node
            .body
            .get("artifact_kind")
            .and_then(Value::as_str)
            .unwrap_or("doc");
        let kind = match req.kind.as_deref() {
            Some(k) if !k.trim().is_empty() => ArtifactKind::parse(k)?,
            _ => ArtifactKind::parse(cur_kind).unwrap_or(ArtifactKind::Doc),
        };
        let cur_fmt = node.body.get("format").and_then(Value::as_str).unwrap_or("markdown");
        let format = match req.format.as_deref() {
            Some(f) if !f.trim().is_empty() => ArtifactFormat::parse(f)?,
            _ => ArtifactFormat::parse(cur_fmt).unwrap_or(ArtifactFormat::Markdown),
        };
        let title = match req.title.as_deref() {
            Some(t) => clean_title(t)?,
            None => node
                .body
                .get("title")
                .and_then(Value::as_str)
                .unwrap_or(&id)
                .to_string(),
        };
        let summary = match req.summary.as_deref() {
            Some(sum) => clean_summary(sum)?,
            None => node
                .body
                .get("summary")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
        };
        let text_body = match req.body {
            Some(b) => clean_body(Some(b))?,
            None => prev_rev
                .as_ref()
                .and_then(|n| n.body.get("body").and_then(Value::as_str))
                .unwrap_or("")
                .to_string(),
        };
        let blob_id = match req.blob_id.as_deref() {
            Some(raw) => verify_optional_blob(&target.store, Some(raw))?,
            None => node
                .body
                .get("blob_id")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
        };
        let tags = match req.tags {
            Some(t) => json!(clean_tags(t)),
            None => node.body.get("tags").cloned().unwrap_or_else(|| json!([])),
        };
        let links = match req.links {
            Some(l) => clean_links(Some(l)),
            None => node.body.get("links").cloned().unwrap_or_else(|| json!({})),
        };
        let author = req
            .author
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.chars().take(64).collect::<String>())
            .unwrap_or_else(|| {
                node.body
                    .get("author")
                    .and_then(Value::as_str)
                    .unwrap_or(&node.owner)
                    .to_string()
            });

        if req.author.as_deref().is_some_and(impromptu_store::is_store_principal) {
            return Err(ApiErr(
                StatusCode::FORBIDDEN,
                "permission denied: reserved principal 'store' is forbidden".into(),
            ));
        }

        let next_ver = cur_ver + 1;
        let now = epoch_now_ms();
        let created_ms = node
            .body
            .get("created_ms")
            .and_then(Value::as_i64)
            .unwrap_or(node.updated_at);
        let mut versions_meta = versions_meta_from_node(&node);
        versions_meta.push(json!({
            "version": next_ver,
            "title": title,
            "summary": summary,
            "format": format.as_str(),
            "author": author,
            "created_ms": now,
        }));
        let updated_body = json!({
            "artifact_kind": kind.as_str(),
            "format": format.as_str(),
            "title": title,
            "summary": summary,
            "artifact_version": next_ver,
            "author": author,
            "tags": tags,
            "links": links,
            "blob_id": blob_id,
            "created_ms": created_ms,
            "updated_ms": now,
            "versions_meta": versions_meta,
        });
        let rev_body = json!({
            "artifact_id": id,
            "version": next_ver,
            "title": title,
            "summary": summary,
            "format": format.as_str(),
            "body": text_body,
            "blob_id": blob_id,
            "author": author,
            "created_ms": now,
        });
        // Single atomic CAS transaction: header update + new immutable revision node.
        let caller = human_caller();
        target
            .store
            .commit_as(
                &caller,
                &[Precondition::NodeVersion {
                    id: id.clone(),
                    expected: node.version,
                }],
                &[
                    CommitOp::PutNode {
                        id: Some(id.clone()),
                        tags: node.tags.clone(),
                        owner: node.owner.clone(),
                        body: updated_body,
                    },
                    CommitOp::PutNode {
                        id: Some(version_node_id(&id, next_ver)),
                        tags: vec![ARTIFACT_VERSION_NODE_KIND.into()],
                        owner: caller.principal.clone(),
                        body: rev_body,
                    },
                ],
            )
            .map_err(|e| {
                let msg = e.to_string();
                if msg.contains("precondition")
                    || msg.contains("version")
                    || msg.contains("conflict")
                {
                    ApiErr(StatusCode::CONFLICT, msg)
                } else {
                    ApiErr(StatusCode::INTERNAL_SERVER_ERROR, msg)
                }
            })?;

        let updated_node = target
            .store
            .node_get(&id)
            .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))?
            .ok_or_else(|| {
                ApiErr(StatusCode::INTERNAL_SERVER_ERROR, "artifact missing after patch".into())
            })?;
        let mut resp = header_from_node(&updated_node);
        if let Some(obj) = resp.as_object_mut() {
            obj.insert("ok".into(), Value::Bool(true));
            obj.insert("store_id".into(), Value::String(target.store_id));
            obj.insert("latest_version".into(), json!(next_ver));
            obj.insert("body".into(), Value::String(text_body));
            obj.insert("versions".into(), Value::Array(versions_meta_from_node(&updated_node)));
        }
        Ok((StatusCode::OK, resp))
    })
    .await
}

pub(crate) async fn handle_delete_artifact(
    State(s): State<AppState>,
    AxumPath(raw_id): AxumPath<String>,
    Query(q): Query<HashMap<String, String>>,
) -> Result<Response, ApiErr> {
    let id = validate_artifact_id(&raw_id)?;
    let sid = extract_store_id_param(&q, None)?;

    run_json_for_store(&s, sid.as_deref(), move |_, target| {
        let node = target
            .store
            .node_get(&id)
            .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))?
            .filter(|n| n.has_tag(ARTIFACT_NODE_KIND))
            .ok_or_else(|| ApiErr::not_found(format!("artifact '{id}' not found")))?;
        let latest_ver = node
            .body
            .get("artifact_version")
            .and_then(Value::as_u64)
            .unwrap_or(1);
        let caller = human_caller();
        let mut ops = Vec::with_capacity(latest_ver as usize + 1);
        for v in 1..=latest_ver {
            ops.push(CommitOp::DeleteNode {
                id: version_node_id(&id, v),
                actor: caller.principal.clone(),
            });
        }
        ops.push(CommitOp::DeleteNode {
            id: node.id.clone(),
            actor: caller.principal.clone(),
        });
        target
            .store
            .commit_as(&caller, &[], &ops)
            .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        Ok((
            StatusCode::OK,
            json!({
                "ok": true,
                "store_id": target.store_id,
                "deleted": id,
            }),
        ))
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn artifact_kind_format_and_id_validation() {
        assert!(matches!(ArtifactKind::parse("report"), Ok(ArtifactKind::Report)));
        assert!(ArtifactKind::parse("script").is_err());
        assert!(matches!(ArtifactFormat::parse("plot-json"), Ok(ArtifactFormat::PlotJson)));
        assert!(ArtifactFormat::parse("javascript").is_err());
        assert_eq!(validate_artifact_id("art-000001").ok().as_deref(), Some("art-000001"));
        assert!(validate_artifact_id("../escape").is_err());
        assert!(clean_title("   ").is_err());
        assert_eq!(
            clean_tags(vec!["Perf".into(), "perf".into(), "  ".into(), "UI".into()]),
            vec!["perf".to_string(), "ui".to_string()]
        );
    }
}
