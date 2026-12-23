//! Unit and integration tests for domain-agnostic typed graph primitives (`NodeKind`, `EdgeKind`,
//! `TypedNode`, `TypedEdge`, `GraphSchemaRegistry`, and `backfill_typed_edges`).

use impromptu_store::{
    backfill_typed_edges, connect_in_process_for_test, in_memory_store, normalize_tag,
    ActorHandleKind, Caller, CommitError, CommitOp, EdgeBackfillRule, EdgeKind, EdgeSchema,
    FieldType, GraphSchemaProvider, GraphSchemaRegistry, Handle, MemoryBackend, NodeKind,
    NodePutReq, NodeQuery, NodeSchema, OpenedStore, Precondition, ProtectedWrites, Store,
    StoreHooks, StoreOpenParams, StoreServerOpener, TypedEdge, TypedNode, MAX_GRAPH_KIND_LEN,
    PROTECTED_WRITES_PLUGIN,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::str::FromStr;
use std::sync::Arc;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum RecordStatus {
    Draft,
    Active,
    Archived,
}

impl RecordStatus {
    const fn as_tag(self) -> &'static str {
        match self {
            Self::Draft => "status:draft",
            Self::Active => "status:active",
            Self::Archived => "status:archived",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
struct DocRecord {
    title: String,
    priority: u8,
    status: RecordStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    summary: Option<String>,
}

impl TypedNode for DocRecord {
    const KIND: &'static str = "doc";

    fn schema() -> NodeSchema {
        NodeSchema::for_type::<Self>(NodeKind::parse(Self::KIND).unwrap())
            .with_field_type("title", FieldType::NonEmptyString)
            .with_deny_unknown_fields(true)
            .with_allowed_status_tags(["draft", "active", "archived"])
            .with_require_status_tag(true)
    }

    fn extra_tags(&self) -> Vec<String> {
        vec![self.status.as_tag().to_string()]
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
struct EntryRecord {
    body: String,
    seq_hint: i64,
}

impl TypedNode for EntryRecord {
    const KIND: &'static str = "entry";

    fn schema() -> NodeSchema {
        NodeSchema::new(NodeKind::parse(Self::KIND).unwrap())
            .with_required_fields(["body", "seq_hint"])
            .with_field_type("body", FieldType::NonEmptyString)
            .with_field_type("seq_hint", FieldType::Integer)
            .with_json_schema(json!({
                "type": "object",
                "properties": {
                    "body": { "type": "string", "minLength": 1, "maxLength": 200 },
                    "seq_hint": { "type": "integer", "minimum": 0 }
                },
                "additionalProperties": false
            }))
    }
}

struct CitesEdge;

impl TypedEdge for CitesEdge {
    const KIND: &'static str = "cites";

    fn schema() -> EdgeSchema {
        EdgeSchema::new(
            EdgeKind::parse(Self::KIND).unwrap(),
            [NodeKind::parse(EntryRecord::KIND).unwrap()],
            [NodeKind::parse(DocRecord::KIND).unwrap()],
        )
    }
}

struct RepliesEdge;

impl TypedEdge for RepliesEdge {
    const KIND: &'static str = "replies_to";

    fn schema() -> EdgeSchema {
        let entry = NodeKind::parse(EntryRecord::KIND).unwrap();
        EdgeSchema::new(EdgeKind::parse(Self::KIND).unwrap(), [entry.clone()], [entry])
    }
}

struct RoutedToEdge;

impl TypedEdge for RoutedToEdge {
    const KIND: &'static str = "routed_to";

    fn schema() -> EdgeSchema {
        EdgeSchema::new(
            EdgeKind::parse(Self::KIND).unwrap(),
            [NodeKind::parse(DocRecord::KIND).unwrap()],
            std::iter::empty(),
        )
        .with_to_actors([ActorHandleKind::Agent, ActorHandleKind::Human])
    }
}

struct SyntheticPluginSchemas;

impl GraphSchemaProvider for SyntheticPluginSchemas {
    fn register_graph_schemas(&self, registry: &mut GraphSchemaRegistry) -> Result<(), String> {
        registry.register_typed_node::<DocRecord>()?;
        registry.register_typed_node::<EntryRecord>()?;
        registry.register_typed_edge::<CitesEdge>()?;
        registry.register_typed_edge::<RepliesEdge>()?;
        registry.register_typed_edge::<RoutedToEdge>()?;
        Ok(())
    }
}

fn test_stores() -> Vec<(&'static str, Store, Option<tempfile::TempDir>)> {
    #[allow(unused_mut)]
    let mut out = vec![("memory", in_memory_store(), None)];
    #[cfg(feature = "sqlite")]
    {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("typed_graph.db");
        let st = impromptu_store::open_sqlite_store(&db).unwrap();
        out.push(("sqlite", st, Some(dir)));
    }
    out
}

#[test]
fn node_kind_and_edge_kind_enforce_canonical_ascii_grammar() {
    let max_exact = format!("k{}", "a".repeat(MAX_GRAPH_KIND_LEN - 1));
    let valid = [
        "a",
        "doc",
        "entry_v2",
        "ns.record",
        "ns:sub_kind",
        "rel-1",
        "plugin.v1:edge-kind_0",
        max_exact.as_str(),
    ];
    for raw in valid {
        let nk = NodeKind::parse(raw).unwrap_or_else(|e| panic!("valid NodeKind '{raw}': {e}"));
        let ek = EdgeKind::from_str(raw).unwrap_or_else(|e| panic!("valid EdgeKind '{raw}': {e}"));
        assert_eq!(nk.as_str(), raw);
        assert_eq!(ek.as_str(), raw);
        assert_eq!(nk.to_string(), raw);
        assert_eq!(ek.as_ref(), raw);
        assert_eq!(NodeKind::try_from(raw.to_string()).unwrap(), nk);
        assert_eq!(EdgeKind::try_from(raw).unwrap(), ek);
        // Every valid NodeKind is an exact fixed point of `normalize_tag`.
        assert_eq!(normalize_tag(nk.as_str()).unwrap(), raw);
        // Serde round-trip preserves canonical value.
        let encoded = serde_json::to_string(&nk).unwrap();
        assert_eq!(serde_json::from_str::<NodeKind>(&encoded).unwrap(), nk);
        assert_eq!(serde_json::from_str::<EdgeKind>(&encoded).unwrap(), ek);
    }

    let too_long = format!("k{}", "a".repeat(MAX_GRAPH_KIND_LEN));
    let invalid = [
        "",
        " ",
        "\t",
        "\n",
        "   ",
        " doc",
        "doc ",
        "doc\n",
        "two words",
        "doc\tkind",
        "Doc",
        "DOC",
        "docKind",
        "0doc",
        "9",
        "_doc",
        ".doc",
        ":doc",
        "-doc",
        "doc:",
        "doc-",
        "a:::b",
        "a/b",
        "a\\b",
        "a$b",
        "a*b",
        "a\0b",
        "nœud",
        too_long.as_str(),
    ];
    for bad in invalid {
        assert!(NodeKind::parse(bad).is_err(), "NodeKind must reject {bad:?}");
        assert!(EdgeKind::parse(bad).is_err(), "EdgeKind must reject {bad:?}");
        let json_str = serde_json::to_string(bad).unwrap();
        assert!(
            serde_json::from_str::<NodeKind>(&json_str).is_err(),
            "Deserialize NodeKind must reject {bad:?}"
        );
        assert!(
            serde_json::from_str::<EdgeKind>(&json_str).is_err(),
            "Deserialize EdgeKind must reject {bad:?}"
        );
    }

    let js = serde_json::to_value(schemars::schema_for!(EdgeKind)).unwrap();
    assert_eq!(js["minLength"], json!(1));
    assert_eq!(js["maxLength"], json!(MAX_GRAPH_KIND_LEN));
    assert_eq!(js["pattern"], json!(impromptu_store::GRAPH_KIND_PATTERN));
}

#[test]
fn commit_and_edge_put_reject_empty_whitespace_and_malformed_edge_kinds() {
    let bad_kinds = [
        "",
        " ",
        "\t",
        " cites",
        "cites ",
        "bad kind",
        "Cites",
        "0cites",
        "_cites",
        ":cites",
        "-cites",
        "cites:",
        "cites-",
        "a:::b",
        "a/b",
    ];
    let dst = Handle::Node("n2".into());

    for (label, store, _guard) in test_stores() {
        let alice = Caller::human("alice").unwrap();
        for bad in bad_kinds {
            assert!(
                store.edge_put_kind(&alice, "n1", &dst, bad).is_err(),
                "{label}: edge_put_kind must reject {bad:?}"
            );
            let res = store.commit_as(
                &alice,
                &[],
                &[CommitOp::PutEdge {
                    actor: "human:alice".into(),
                    src: "n1".into(),
                    dst: dst.clone(),
                    kind: Some(bad.to_string()),
                }],
            );
            assert!(
                matches!(res, Err(CommitError::Validation(ref msg)) if msg.contains("edge kind")),
                "{label}: PutEdge Some({bad:?}) must fail with edge kind Validation, got {res:?}"
            );
        }

        // Valid canonical edge kind succeeds immediately.
        let ok_edge = store.edge_put_kind(&alice, "n1", &dst, "cites").unwrap();
        assert_eq!(ok_edge.kind, "cites");

        // Turning on require_non_empty_edge_kinds also rejects omitted (`kind: None`) edge writes.
        store.set_require_non_empty_edge_kinds(true).unwrap();
        assert!(
            store.edge_put(&alice, "n1", &dst).is_err(),
            "{label}: edge_put (omitted kind) must fail when require_non_empty_edge_kinds=true"
        );
        let omitted = store.commit_as(
            &alice,
            &[],
            &[CommitOp::PutEdge {
                actor: "human:alice".into(),
                src: "n1".into(),
                dst: dst.clone(),
                kind: None,
            }],
        );
        assert!(
            matches!(omitted, Err(CommitError::Validation(ref msg)) if msg.contains("edge kind")),
            "{label}: PutEdge None must fail when require_non_empty_edge_kinds=true, got {omitted:?}"
        );

        // Even an unguarded store rejects explicit `Some("")` at `validate_commit_inputs`.
        let raw_store = in_memory_store().without_protected_writes();
        let raw_res = raw_store.commit_as(
            &alice,
            &[],
            &[CommitOp::PutEdge {
                actor: "human:alice".into(),
                src: "n1".into(),
                dst: dst.clone(),
                kind: Some(String::new()),
            }],
        );
        assert!(matches!(raw_res, Err(CommitError::Validation(ref msg)) if msg.contains("edge kind")));
    }
}

#[test]
fn typed_node_and_typed_edge_round_trip_cas_and_type_checks() {
    for (label, store, _guard) in test_stores() {
        let alice = Caller::human("alice").unwrap();
        store.register_schema_provider(&SyntheticPluginSchemas).unwrap();
        store.set_enforce_registered_schemas(true).unwrap();

        let doc = DocRecord {
            title: "Spec v1".into(),
            priority: 1,
            status: RecordStatus::Draft,
            summary: Some("initial".into()),
        };
        let created = store.put_typed(&alice, Some("doc-1"), &doc).unwrap();
        assert_eq!(created.id, "doc-1", "{label}");
        assert_eq!(created.kind.as_str(), "doc");
        assert_eq!(created.version, 1);
        assert_eq!(created.data, doc);
        assert!(created.tags.contains(&"doc".to_string()));
        assert!(created.tags.contains(&"status:draft".to_string()));

        // Auto-generated node ID also validates and round-trips.
        let auto_entry = store
            .put_typed(&alice, None, &EntryRecord { body: "first note".into(), seq_hint: 0 })
            .unwrap();
        assert!(!auto_entry.id.is_empty());
        assert_eq!(store.get_typed::<EntryRecord>(&auto_entry.id).unwrap(), Some(auto_entry.clone()));
        assert_eq!(store.get_typed::<DocRecord>("missing-id").unwrap(), None);

        // Decoding an EntryRecord as DocRecord fails cleanly because kind tag mismatches.
        let mismatch = store.get_typed::<DocRecord>(&auto_entry.id).unwrap_err();
        assert!(mismatch.contains("doc"), "unexpected error: {mismatch}");

        // CAS update transitions status and bumps version; stale version fails.
        let updated_doc = DocRecord { status: RecordStatus::Active, ..doc.clone() };
        assert!(store
            .put_typed_cas(&alice, Some("doc-1"), &updated_doc, &[], Some(99))
            .is_err());
        let v2 = store
            .put_typed_cas(
                &alice,
                Some("doc-1"),
                &updated_doc,
                &["topic:graph".into()],
                Some(created.version),
            )
            .unwrap();
        assert_eq!(v2.version, 2);
        assert_eq!(v2.data.status, RecordStatus::Active);
        assert!(v2.tags.contains(&"status:active".to_string()));
        assert!(!v2.tags.contains(&"status:draft".to_string()));
        assert!(v2.tags.contains(&"topic:graph".to_string()));

        // `query_typed` scopes automatically to `T::KIND` and merges caller filters.
        let active_docs = store
            .query_typed::<DocRecord>(NodeQuery {
                tags: vec!["status:active".into()],
                ..Default::default()
            })
            .unwrap();
        assert_eq!(active_docs.len(), 1);
        assert_eq!(active_docs[0].id, "doc-1");

        // Typed edges round-trip, filter by src/dst, and unlink cleanly.
        let doc_handle = Handle::Node("doc-1".into());
        let linked = store.link_typed::<CitesEdge>(&alice, &auto_entry.id, &doc_handle).unwrap();
        assert_eq!(linked.src, auto_entry.id);
        assert_eq!(linked.dst, doc_handle);
        assert_eq!(linked.kind.as_str(), "cites");

        let reply = store
            .put_typed(&alice, Some("entry-2"), &EntryRecord { body: "follow up".into(), seq_hint: 1 })
            .unwrap();
        store
            .link_typed::<RepliesEdge>(&alice, &reply.id, &Handle::Node(auto_entry.id.clone()))
            .unwrap();
        store
            .link_typed::<RoutedToEdge>(&alice, "doc-1", &Handle::Agent("worker1".into()))
            .unwrap();

        let out_cites = store.edges_typed::<CitesEdge>(Some(&auto_entry.id), None).unwrap();
        assert_eq!(out_cites, vec![linked.clone()]);
        let in_cites = store.edges_typed::<CitesEdge>(None, Some(&doc_handle)).unwrap();
        assert_eq!(in_cites, vec![linked]);
        assert!(store.edges_typed::<RepliesEdge>(Some(&auto_entry.id), None).unwrap().is_empty());
        assert_eq!(store.edges_typed::<RoutedToEdge>(Some("doc-1"), None).unwrap().len(), 1);

        assert!(store.unlink_typed::<CitesEdge>(&alice, &auto_entry.id, &doc_handle).unwrap());
        assert!(!store.unlink_typed::<CitesEdge>(&alice, &auto_entry.id, &doc_handle).unwrap());
        assert!(store.edges_typed::<CitesEdge>(None, None).unwrap().is_empty());
    }
}

#[test]
fn graph_schema_registry_enforces_invariants_inside_protected_writes_with_zero_extra_hooks() {
    for (label, store, _guard) in test_stores() {
        let before_funcs: Vec<String> = store
            .hooks_context_snapshot()
            .unwrap()
            .funcs
            .iter()
            .map(|f| f.name.clone())
            .collect();
        assert_eq!(before_funcs, vec![PROTECTED_WRITES_PLUGIN], "{label}");

        store.register_schema_provider(&SyntheticPluginSchemas).unwrap();
        // Idempotent re-registration of identical schemas is allowed.
        store.register_typed_node::<DocRecord>().unwrap();
        store.register_typed_edge::<CitesEdge>().unwrap();
        // Conflicting schema for an already-registered kind is rejected.
        assert!(store
            .register_node_schema(NodeSchema::new(NodeKind::parse("doc").unwrap()))
            .is_err());
        assert!(store
            .register_edge_schema(EdgeSchema::any(EdgeKind::parse("cites").unwrap()))
            .is_err());

        // Zero new `store.commit.before` (or `.after`) hooks were installed.
        let after_funcs: Vec<String> = store
            .hooks_context_snapshot()
            .unwrap()
            .funcs
            .iter()
            .map(|f| f.name.clone())
            .collect();
        assert_eq!(after_funcs, vec![PROTECTED_WRITES_PLUGIN], "{label}");

        let alice = Caller::human("alice").unwrap();
        let sys = Caller::store();
        let worker = Caller::agent("w1").unwrap();

        // Migration-safe mode (default `enforce_registered_schemas = false`): unregistered kinds pass.
        store
            .node_put(
                &alice,
                NodePutReq {
                    id: Some("legacy-node".into()),
                    tags: vec!["unregistered_kind".into()],
                    body: json!({"anything": true}),
                    expected_version: None,
                },
            )
            .unwrap();
        store
            .edge_put_kind(&alice, "legacy-node", &Handle::Node("legacy-node".into()), "custom_rel")
            .unwrap();

        // Registered node schema violations are rejected in migration-safe mode across all callers.
        let bad_docs: Vec<(&str, Vec<&str>, Value)> = vec![
            ("non-object body", vec!["doc", "status:draft"], json!("not-an-object")),
            (
                "missing required field",
                vec!["doc", "status:draft"],
                json!({"title": "x", "status": "draft"}),
            ),
            (
                "empty NonEmptyString title",
                vec!["doc", "status:draft"],
                json!({"title": "   ", "priority": 1, "status": "draft"}),
            ),
            (
                "invalid enum variant in json_schema",
                vec!["doc", "status:draft"],
                json!({"title": "ok", "priority": 1, "status": "bogus"}),
            ),
            (
                "unknown field under deny_unknown_fields",
                vec!["doc", "status:draft"],
                json!({"title": "ok", "priority": 1, "status": "draft", "extra": 1}),
            ),
            (
                "missing required status tag",
                vec!["doc"],
                json!({"title": "ok", "priority": 1, "status": "draft"}),
            ),
            (
                "disallowed status tag",
                vec!["doc", "status:unknown"],
                json!({"title": "ok", "priority": 1, "status": "draft"}),
            ),
            (
                "multiple status tags",
                vec!["doc", "status:draft", "status:active"],
                json!({"title": "ok", "priority": 1, "status": "draft"}),
            ),
            (
                "ambiguous multiple registered node kinds",
                vec!["doc", "entry", "status:draft"],
                json!({"title": "ok", "priority": 1, "status": "draft", "body": "hi", "seq_hint": 1}),
            ),
        ];
        for (case, tags, body) in bad_docs {
            for caller in [&alice, &sys, &worker] {
                let err = store.node_put(
                    caller,
                    NodePutReq {
                        id: None,
                        tags: tags.iter().map(|s| (*s).to_string()).collect(),
                        body: body.clone(),
                        expected_version: None,
                    },
                );
                assert!(err.is_err(), "{label}: case '{case}' must fail for {caller:?}");
            }
        }

        // JSON schema numeric minimum on EntryRecord.
        assert!(store
            .put_typed(&alice, Some("bad-entry"), &EntryRecord { body: "ok".into(), seq_hint: -1 })
            .is_err());

        // Seed valid `doc-1` and `entry-1`.
        store
            .put_typed(
                &alice,
                Some("doc-1"),
                &DocRecord {
                    title: "Valid".into(),
                    priority: 2,
                    status: RecordStatus::Draft,
                    summary: None,
                },
            )
            .unwrap();
        store
            .put_typed(&alice, Some("entry-1"), &EntryRecord { body: "hello".into(), seq_hint: 1 })
            .unwrap();

        // PatchNode, AddTags, RemoveTags, and kind-mutation invariants:
        assert!(store.node_patch(&alice, "doc-1", json!({"priority": "wrong"}), None).is_err());
        assert!(store.node_patch(&alice, "doc-1", json!({"title": null}), None).is_err());
        assert!(store.node_add_tags(&alice, "doc-1", vec!["status:active".into()], None).is_err());
        assert!(store.node_add_tags(&alice, "doc-1", vec!["status:bogus".into()], None).is_err());
        assert!(store.node_add_tags(&alice, "doc-1", vec!["entry".into()], None).is_err());
        assert!(store
            .node_remove_tags(&alice, "doc-1", vec!["status:draft".into()], None)
            .is_err());
        assert!(store.node_remove_tags(&alice, "doc-1", vec!["doc".into()], None).is_err());

        // Atomic status swap (`[RemoveTags, AddTags]` and `[AddTags, RemoveTags]`) succeeds.
        store
            .commit_as(
                &alice,
                &[],
                &[
                    CommitOp::RemoveTags {
                        id: "doc-1".into(),
                        tags: vec!["status:draft".into()],
                        actor: "human:alice".into(),
                    },
                    CommitOp::AddTags {
                        id: "doc-1".into(),
                        tags: vec!["status:active".into()],
                        actor: "human:alice".into(),
                    },
                ],
            )
            .unwrap();
        store
            .commit_as(
                &alice,
                &[],
                &[
                    CommitOp::AddTags {
                        id: "doc-1".into(),
                        tags: vec!["status:archived".into()],
                        actor: "human:alice".into(),
                    },
                    CommitOp::RemoveTags {
                        id: "doc-1".into(),
                        tags: vec!["status:active".into()],
                        actor: "human:alice".into(),
                    },
                ],
            )
            .unwrap();

        // Registered EdgeSchema rejects wrong from_kind, wrong to_kind, missing nodes, and
        // disallowed handle categories (`role:*` on `RoutedToEdge`).
        assert!(store
            .link_typed::<CitesEdge>(&alice, "doc-1", &Handle::Node("doc-1".into()))
            .is_err());
        assert!(store
            .link_typed::<CitesEdge>(&alice, "entry-1", &Handle::Node("entry-1".into()))
            .is_err());
        assert!(store
            .link_typed::<CitesEdge>(&alice, "entry-1", &Handle::Node("nonexistent".into()))
            .is_err());
        assert!(store
            .link_typed::<CitesEdge>(&alice, "entry-1", &Handle::Agent("w1".into()))
            .is_err());
        assert!(store
            .link_typed::<RoutedToEdge>(&alice, "doc-1", &Handle::Role("reviewer".into()))
            .is_err());

        // Atomic commit creating both endpoints + linking them succeeds, while linking to a node
        // deleted in the same commit is rejected.
        store
            .commit_as(
                &alice,
                &[],
                &[
                    CommitOp::PutNode {
                        id: Some("entry-batch".into()),
                        tags: vec!["entry".into()],
                        owner: "human:alice".into(),
                        body: json!({"body": "batched", "seq_hint": 2}),
                    },
                    CommitOp::PutEdge {
                        actor: "human:alice".into(),
                        src: "entry-batch".into(),
                        dst: Handle::Node("doc-1".into()),
                        kind: Some("cites".into()),
                    },
                ],
            )
            .unwrap();
        assert!(store
            .commit_as(
                &alice,
                &[],
                &[
                    CommitOp::PutEdge {
                        actor: "human:alice".into(),
                        src: "entry-1".into(),
                        dst: Handle::Node("doc-1".into()),
                        kind: Some("cites".into()),
                    },
                    CommitOp::DeleteNode { id: "doc-1".into(), actor: "human:alice".into() },
                ],
            )
            .is_err());

        // Flip strict mode (`enforce_registered_schemas = true`): rejects untyped/unregistered
        // nodes and edges, preserves built-in `state:<scope>:<key>` KV writes, and rejects spoofed
        // non-state nodes tagged `["state"]`.
        store.set_enforce_registered_schemas(true).unwrap();
        assert_eq!(store.hooks_context_snapshot().unwrap().funcs.len(), 1);

        assert!(store
            .node_put(
                &alice,
                NodePutReq {
                    id: Some("untyped".into()),
                    tags: vec![],
                    body: json!({"a": 1}),
                    expected_version: None,
                },
            )
            .is_err());
        assert!(store
            .node_put(
                &alice,
                NodePutReq {
                    id: Some("unknown".into()),
                    tags: vec!["unknown_kind".into()],
                    body: json!({"a": 1}),
                    expected_version: None,
                },
            )
            .is_err());
        assert!(store
            .node_put(
                &alice,
                NodePutReq {
                    id: Some("spoofed-state".into()),
                    tags: vec!["state".into()],
                    body: json!(42),
                    expected_version: None,
                },
            )
            .is_err());
        assert!(store
            .node_put(
                &alice,
                NodePutReq {
                    id: Some("state:spoofed".into()),
                    tags: vec!["state".into()],
                    body: json!(42),
                    expected_version: None,
                },
            )
            .is_err());
        assert!(store
            .edge_put_kind(&alice, "entry-1", &Handle::Node("doc-1".into()), "unregistered_rel")
            .is_err());
        assert!(store.edge_put(&alice, "entry-1", &Handle::Node("doc-1".into())).is_err());

        // Built-in scoped `StatePutFn` (`state:agent:w1:cursor`) keeps working with scalar JSON.
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let put_state = store.scoped_state_put_fn("agent:w1");
        let get_state = store.scoped_state_fn("agent:w1");
        rt.block_on(async {
            put_state(std::collections::BTreeMap::from([("cursor".into(), Some(json!(7)))]))
                .await
                .unwrap();
            assert_eq!(get_state("cursor".into()).await.unwrap(), Some(json!(7)));
        });
    }

    // Fail-closed registration when ProtectedWrites is disabled or hooks are detached.
    let unguarded = in_memory_store().without_protected_writes();
    assert!(unguarded.register_typed_node::<DocRecord>().is_err());
    let unhooked = in_memory_store().without_hooks();
    assert!(unhooked.register_typed_node::<DocRecord>().is_err());
}

#[test]
fn rpc_store_commit_enforces_edge_kind_grammar_and_graph_schema_registry() {
    struct FixedOpener {
        backend: Arc<MemoryBackend>,
        hooks: Arc<StoreHooks>,
    }
    impl StoreServerOpener for FixedOpener {
        fn open(
            &self,
            _params: &StoreOpenParams,
        ) -> Result<OpenedStore, impromptu_core::rpc::RpcError> {
            Ok(OpenedStore {
                backend: self.backend.clone(),
                backend_name: "memory".into(),
                path: None,
                shared_hooks: Some(self.hooks.clone()),
            })
        }
    }

    let backend = Arc::new(MemoryBackend::new());
    let hooks =
        StoreHooks::with_default_policy("rpc-typed", backend.clone(), ProtectedWrites::default())
            .unwrap();
    hooks.register_schema_provider(&SyntheticPluginSchemas).unwrap();
    hooks.set_enforce_registered_schemas(true).unwrap();
    let opener: Arc<dyn StoreServerOpener> = Arc::new(FixedOpener { backend, hooks });
    let rpc_backend = connect_in_process_for_test(
        opener,
        StoreOpenParams { target: ":memory:".into(), ..Default::default() },
    )
    .unwrap();
    let client = Store::from_backend(Arc::new(rpc_backend));
    let alice = Caller::human("alice").unwrap();

    // Valid typed writes succeed over OOP `store/commit` wire protocol.
    let d = client
        .put_typed(
            &alice,
            Some("d1"),
            &DocRecord {
                title: "Wire Doc".into(),
                priority: 1,
                status: RecordStatus::Active,
                summary: None,
            },
        )
        .unwrap();
    let e = client
        .put_typed(&alice, Some("e1"), &EntryRecord { body: "wire entry".into(), seq_hint: 3 })
        .unwrap();
    client.link_typed::<CitesEdge>(&alice, &e.id, &Handle::Node(d.id.clone())).unwrap();
    assert_eq!(client.edges_typed::<CitesEdge>(Some("e1"), None).unwrap().len(), 1);

    // Empty, malformed, unregistered, and wrong-endpoint edges are all rejected over RPC.
    assert!(client.edge_put(&alice, "e1", &Handle::Node("d1".into())).is_err());
    assert!(client.edge_put_kind(&alice, "e1", &Handle::Node("d1".into()), "").is_err());
    assert!(client.edge_put_kind(&alice, "e1", &Handle::Node("d1".into()), " cites").is_err());
    assert!(client.edge_put_kind(&alice, "e1", &Handle::Node("d1".into()), "unknown").is_err());
    assert!(client.link_typed::<CitesEdge>(&alice, "d1", &Handle::Node("e1".into())).is_err());
    assert!(client
        .node_put(
            &alice,
            NodePutReq {
                id: Some("bad".into()),
                tags: vec!["unregistered".into()],
                body: json!({}),
                expected_version: None,
            },
        )
        .is_err());
}

#[test]
fn backfill_typed_edges_idempotently_migrates_empty_and_alias_edges_and_deduplicates() {
    let entry_kind = NodeKind::parse("entry").unwrap();
    let doc_kind = NodeKind::parse("doc").unwrap();
    let replies_to = EdgeKind::parse("replies_to").unwrap();
    let about = EdgeKind::parse("about").unwrap();
    let assigned = EdgeKind::parse("routed_to").unwrap();

    let rules = vec![
        // Legacy singular alias -> canonical plural.
        EdgeBackfillRule::rename("reply_to", replies_to.clone()),
        // Legacy untyped `""` between two `entry` nodes -> `replies_to`.
        EdgeBackfillRule::rename("", replies_to.clone())
            .when_from_kinds([entry_kind.clone()])
            .when_to_kinds([entry_kind.clone()]),
        // Legacy untyped `""` from `doc` to an agent handle -> `routed_to`.
        EdgeBackfillRule::rename("", assigned.clone())
            .when_from_kinds([doc_kind])
            .when_to_actors([ActorHandleKind::Agent]),
        // Catch-all fallback for remaining legacy untyped `""` edges -> `about`.
        EdgeBackfillRule::rename("", about.clone()),
    ];

    for (label, store, _guard) in test_stores() {
        let alice = Caller::human("alice").unwrap();
        let sys = Caller::store();

        for id in ["e1", "e2", "e3", "e4", "e5"] {
            store
                .put_typed(&alice, Some(id), &EntryRecord { body: id.into(), seq_hint: 1 })
                .unwrap();
        }
        store
            .put_typed(
                &alice,
                Some("d1"),
                &DocRecord {
                    title: "Target".into(),
                    priority: 0,
                    status: RecordStatus::Active,
                    summary: None,
                },
            )
            .unwrap();

        // Seed legacy untyped `""` and `"reply_to"` edges alongside already-canonical rows.
        store.edge_put(&alice, "e2", &Handle::Node("e1".into())).unwrap(); // "" entry->entry => replies_to
        store.edge_put(&alice, "e2", &Handle::Node("d1".into())).unwrap(); // "" entry->doc   => about
        store.edge_put(&alice, "d1", &Handle::Agent("w1".into())).unwrap(); // "" doc->agent   => routed_to
        store.edge_put_kind(&alice, "e3", &Handle::Node("e1".into()), "reply_to").unwrap(); // => replies_to
        // Duplicate pair: both legacy `reply_to` and canonical `replies_to` exist.
        store.edge_put_kind(&alice, "e4", &Handle::Node("e1".into()), "reply_to").unwrap();
        store.edge_put_kind(&alice, "e4", &Handle::Node("e1".into()), "replies_to").unwrap();
        // Double-legacy pair: both `""` and `reply_to` map to `replies_to`.
        store.edge_put(&alice, "e5", &Handle::Node("e1".into())).unwrap();
        store.edge_put_kind(&alice, "e5", &Handle::Node("e1".into()), "reply_to").unwrap();
        // Unrelated canonical edge must remain untouched.
        store.edge_put_kind(&alice, "e1", &Handle::Node("d1".into()), "cites").unwrap();

        // Backfill works even AFTER schemas and strict enforcement are turned on!
        store.register_schema_provider(&SyntheticPluginSchemas).unwrap();
        store.register_edge_schema(EdgeSchema::any(about.clone())).unwrap();
        store.set_enforce_registered_schemas(true).unwrap();

        // Legacy `""` edges remain readable prior to backfill without crashing.
        assert_eq!(store.edge_list_kind(None, None, Some("")).unwrap().len(), 4, "{label}");

        let r1 = backfill_typed_edges(&store, &sys, &rules).unwrap();
        assert_eq!(r1.scanned, 7, "{label}");
        assert_eq!(r1.migrated, 5, "{label}");
        assert_eq!(r1.deduplicated, 2, "{label}");
        assert_eq!(r1.unmatched, 0, "{label}");
        assert_eq!(r1.per_kind.get(&replies_to), Some(&3), "{label}");
        assert_eq!(r1.per_kind.get(&about), Some(&1), "{label}");
        assert_eq!(r1.per_kind.get(&assigned), Some(&1), "{label}");

        // Zero legacy `""` or `"reply_to"` edges remain.
        assert!(store.edge_list_kind(None, None, Some("")).unwrap().is_empty());
        assert!(store.edge_list_kind(None, None, Some("reply_to")).unwrap().is_empty());

        // Exact migrated edge set verified.
        let mut replies: Vec<String> = store
            .edges_typed::<RepliesEdge>(None, Some(&Handle::Node("e1".into())))
            .unwrap()
            .into_iter()
            .map(|e| e.src)
            .collect();
        replies.sort();
        assert_eq!(replies, vec!["e2", "e3", "e4", "e5"]);
        assert_eq!(
            store.edge_list_kind(Some("e2"), Some("node:d1"), Some("about")).unwrap().len(),
            1
        );
        assert_eq!(
            store.edges_typed::<RoutedToEdge>(Some("d1"), None).unwrap()[0].dst,
            Handle::Agent("w1".into())
        );
        assert_eq!(store.edges_typed::<CitesEdge>(Some("e1"), None).unwrap().len(), 1);

        // Second execution is a strict no-op (0 rewrites, 0 commits/events emitted).
        let seq_before = store.head_seq().unwrap();
        let r2 = store.backfill_typed_edges(&sys, &rules).unwrap();
        assert_eq!(r2.scanned, 0);
        assert_eq!(r2.migrated, 0);
        assert_eq!(r2.deduplicated, 0);
        assert_eq!(r2.unmatched, 0);
        assert_eq!(store.head_seq().unwrap(), seq_before);
    }
}

#[cfg(feature = "sqlite")]
#[test]
fn existing_sqlite_db_with_raw_legacy_empty_edges_opens_reads_and_backfills_across_chunks() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("legacy_live.db");
    {
        let st = impromptu_store::open_sqlite_store(&db).unwrap();
        let alice = Caller::human("alice").unwrap();
        st.put_typed(&alice, Some("root"), &EntryRecord { body: "root".into(), seq_hint: 0 })
            .unwrap();
    }
    // Inject 150 raw `kind = ''` rows + 1 `kind = 'reply_to'` row directly into SQLite, mimicking
    // a pre-upgrade `store.db` opened at startup (spanning the 128-edge backfill chunk boundary).
    {
        let conn = rusqlite::Connection::open(&db).unwrap();
        for i in 0..150 {
            conn.execute(
                "INSERT INTO edges (src, dst, kind, created_at) VALUES (?1, 'node:root', '', 1000)",
                [format!("orphan-{i}")],
            )
            .unwrap();
        }
        conn.execute(
            "INSERT INTO edges (src, dst, kind, created_at) VALUES ('root', 'node:root', 'reply_to', 1000)",
            [],
        )
        .unwrap();
    }

    // Reopening the DB and listing all edges succeeds without error.
    let reopened = impromptu_store::open_sqlite_store(&db).unwrap();
    assert_eq!(reopened.edge_list(None, None).unwrap().len(), 151);

    let replies_to = EdgeKind::parse("replies_to").unwrap();
    let about = EdgeKind::parse("about").unwrap();
    let rules = [
        EdgeBackfillRule::rename("reply_to", replies_to.clone()),
        EdgeBackfillRule::rename("", about.clone()),
    ];
    let rep = reopened.backfill_typed_edges(&Caller::store(), &rules).unwrap();
    assert_eq!(rep.scanned, 151);
    assert_eq!(rep.migrated, 151);
    assert_eq!(rep.deduplicated, 0);
    assert_eq!(rep.per_kind.get(&replies_to), Some(&1));
    assert_eq!(rep.per_kind.get(&about), Some(&150));
    assert!(reopened.edge_list_kind(None, None, Some("")).unwrap().is_empty());
    assert!(reopened.edge_list_kind(None, None, Some("reply_to")).unwrap().is_empty());

    // Idempotent second run.
    let rep2 = reopened.backfill_typed_edges(&Caller::store(), &rules).unwrap();
    assert_eq!(rep2.migrated, 0);
    assert_eq!(rep2.scanned, 0);

    // Precondition guard works with explicit legacy empty check when no row remains.
    reopened
        .commit_as(
            &Caller::store(),
            &[Precondition::EdgeExists {
                src: "orphan-0".into(),
                dst: Handle::Node("root".into()),
                kind: Some("about".into()),
                exists: true,
            }],
            &[],
        )
        .unwrap();
}

#[test]
fn graph_schema_registry_scales_in_o1_across_hundreds_of_registered_schemas() {
    let store = in_memory_store();
    store
        .register_graph_schemas(|reg| {
            for i in 0..256 {
                let nk = NodeKind::parse(&format!("kind_{i}")).unwrap();
                reg.register_node(
                    NodeSchema::new(nk.clone())
                        .with_required_fields(["label"])
                        .with_field_type("label", FieldType::NonEmptyString)
                        .with_allowed_status_tags(["ready", "done"]),
                )?;
                let ek = EdgeKind::parse(&format!("rel_{i}")).unwrap();
                let next = NodeKind::parse(&format!("kind_{}", (i + 1) % 256)).unwrap();
                reg.register_edge(EdgeSchema::new(ek, [nk], [next]))?;
            }
            reg.enforce_registered_schemas = true;
            Ok(())
        })
        .unwrap();

    // Still only the single built-in `ProtectedWrites` hook.
    assert_eq!(store.hooks_context_snapshot().unwrap().funcs.len(), 1);
    let reg = store.graph_schema_registry();
    assert_eq!(reg.node_schemas().len(), 256);
    assert_eq!(reg.edge_schemas().len(), 256);

    // Serde round-trip of the registry preserves all compiled schemas and flags.
    let wire = serde_json::to_string(&reg).unwrap();
    let decoded: GraphSchemaRegistry = serde_json::from_str(&wire).unwrap();
    assert_eq!(decoded, reg);

    let alice = Caller::human("alice").unwrap();
    store
        .node_put(
            &alice,
            NodePutReq {
                id: Some("n-42".into()),
                tags: vec!["kind_42".into(), "status:ready".into()],
                body: json!({"label": "alpha"}),
                expected_version: None,
            },
        )
        .unwrap();
    store
        .node_put(
            &alice,
            NodePutReq {
                id: Some("n-43".into()),
                tags: vec!["kind_43".into(), "status:done".into()],
                body: json!({"label": "beta"}),
                expected_version: None,
            },
        )
        .unwrap();
    store.edge_put_kind(&alice, "n-42", &Handle::Node("n-43".into()), "rel_42").unwrap();
    assert!(store.edge_put_kind(&alice, "n-43", &Handle::Node("n-42".into()), "rel_42").is_err());
    assert!(store.edge_put_kind(&alice, "n-42", &Handle::Node("n-43".into()), "rel_99").is_err());
}

#[test]
fn actor_source_edges_create_only_patch_and_partial_backfill_rules() {
    let store = in_memory_store();
    let doc_kind = NodeKind::parse("doc").unwrap();
    let watch_kind = EdgeKind::parse("watches").unwrap();
    store.register_typed_node::<DocRecord>().unwrap();
    store.register_typed_node::<EntryRecord>().unwrap();
    store
        .register_edge_schema(
            EdgeSchema::new(watch_kind.clone(), std::iter::empty(), [doc_kind.clone()])
                .with_from_actors([ActorHandleKind::Agent, ActorHandleKind::Human]),
        )
        .unwrap();

    let alice = Caller::human("alice").unwrap();
    let w1 = Caller::agent("w1").unwrap();

    // Seed a legacy `""` edge that won't match a constrained backfill rule (counted in `unmatched`).
    store
        .put_typed(&alice, Some("e1"), &EntryRecord { body: "note".into(), seq_hint: 1 })
        .unwrap();
    store.edge_put(&alice, "e1", &Handle::Node("e1".into())).unwrap();

    store.set_enforce_registered_schemas(true).unwrap();

    // Create-only PatchNode (`expected: 0`) without a registered kind tag is rejected in strict mode,
    // while paired `[PatchNode(expected: 0), AddTags(["entry"])]` succeeds atomically.
    assert!(store
        .commit_as(
            &alice,
            &[Precondition::NodeVersion { id: "patched-bad".into(), expected: 0 }],
            &[CommitOp::PatchNode {
                id: "patched-bad".into(),
                patch: json!({"body": "x", "seq_hint": 1}),
                actor: "human:alice".into(),
            }],
        )
        .is_err());
    store
        .commit_as(
            &alice,
            &[Precondition::NodeVersion { id: "patched-ok".into(), expected: 0 }],
            &[
                CommitOp::PatchNode {
                    id: "patched-ok".into(),
                    patch: json!({"body": "created via patch", "seq_hint": 5}),
                    actor: "human:alice".into(),
                },
                CommitOp::AddTags {
                    id: "patched-ok".into(),
                    tags: vec!["entry".into()],
                    actor: "human:alice".into(),
                },
            ],
        )
        .unwrap();
    assert_eq!(store.get_typed::<EntryRecord>("patched-ok").unwrap().unwrap().data.seq_hint, 5);

    // `from_actor_kinds` permits `agent:w1 -> node:d1` and rejects `node:e1 -> node:d1` and
    // `agent:w1 -> node:e1`.
    store
        .put_typed(
            &alice,
            Some("d1"),
            &DocRecord {
                title: "Watched".into(),
                priority: 1,
                status: RecordStatus::Draft,
                summary: None,
            },
        )
        .unwrap();
    store.edge_put_typed(&w1, "agent:w1", &Handle::Node("d1".into()), &watch_kind).unwrap();
    assert!(store
        .edge_put_typed(&w1, "agent:w1", &Handle::Node("e1".into()), &watch_kind)
        .is_err());
    assert!(store.edge_put_typed(&alice, "e1", &Handle::Node("d1".into()), &watch_kind).is_err());

    // Narrow rule (requiring `doc` destination) leaves `(e1, node:e1, "")` unmatched and intact.
    let narrow = [EdgeBackfillRule::rename("", watch_kind).when_to_kinds([doc_kind])];
    let rep = store.backfill_typed_edges(&Caller::store(), &narrow).unwrap();
    assert_eq!(rep.scanned, 1);
    assert_eq!(rep.migrated, 0);
    assert_eq!(rep.unmatched, 1);
    assert_eq!(store.edge_list_kind(Some("e1"), None, Some("")).unwrap().len(), 1);

    // Typed `CommitOp` constructors support atomic multi-op commits and client-side schema checks.
    store.register_typed_edge::<CitesEdge>().unwrap();
    let put_doc = CommitOp::put_typed_node(
        Some("d2".into()),
        "human:alice",
        &DocRecord {
            title: "Atomic".into(),
            priority: 3,
            status: RecordStatus::Active,
            summary: None,
        },
    )
    .unwrap();
    let put_edge =
        CommitOp::put_typed_edge::<CitesEdge>("human:alice", "e1", Handle::Node("d2".into()))
            .unwrap();
    store.commit_as(&alice, &[], &[put_doc, put_edge]).unwrap();
    assert_eq!(store.edges_typed::<CitesEdge>(Some("e1"), None).unwrap().len(), 1);
    assert!(CommitOp::put_typed_node(
        Some("bad-doc".into()),
        "human:alice",
        &DocRecord {
            title: "   ".into(),
            priority: 1,
            status: RecordStatus::Draft,
            summary: None,
        },
    )
    .is_err());
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "state", rename_all = "snake_case")]
enum LifecycleVariant {
    Queued {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
    Accepted {
        by: String,
        at_ms: i64,
        revision: String,
    },
    Rejected {
        by: String,
        at_ms: i64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        note: Option<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
enum ExternalChoice {
    Empty,
    Count(u32),
    Pair(u32, String),
    Detail { code: u16, label: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "mode", content = "arg", rename_all = "snake_case")]
enum AdjacentAction {
    Reset,
    Retry(u32),
    Patch { path: String, force: bool },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
struct NestedMetric {
    name: String,
    samples: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
struct RecursiveOutline {
    heading: String,
    #[serde(default)]
    children: Vec<RecursiveOutline>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
struct CompositeRecord {
    r#type: String,
    target_kind: NodeKind,
    lifecycle: LifecycleVariant,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    prior_lifecycle: Option<LifecycleVariant>,
    nullable_lifecycle: Option<LifecycleVariant>,
    choice: ExternalChoice,
    opt_choice: Option<ExternalChoice>,
    action: AdjacentAction,
    opt_action: Option<AdjacentAction>,
    primary: NestedMetric,
    metrics: Vec<NestedMetric>,
    by_key: std::collections::BTreeMap<String, NestedMetric>,
    bounds: (u32, String),
    outline: RecursiveOutline,
}

impl TypedNode for CompositeRecord {
    const KIND: &'static str = "composite";

    fn schema() -> NodeSchema {
        NodeSchema::for_type::<Self>(Self::kind().expect("valid KIND"))
            .with_deny_unknown_fields(true)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
struct FlattenedMeta {
    author: String,
    epoch: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
struct FlattenedStateRecord {
    label: String,
    #[serde(flatten)]
    meta: FlattenedMeta,
    #[serde(flatten)]
    lifecycle: LifecycleVariant,
}

impl TypedNode for FlattenedStateRecord {
    const KIND: &'static str = "flat_state";

    fn schema() -> NodeSchema {
        NodeSchema::for_type::<Self>(Self::kind().expect("valid KIND"))
            .with_deny_unknown_fields(true)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
struct FlattenedMapRecord {
    label: String,
    #[serde(flatten)]
    counters: std::collections::BTreeMap<String, u32>,
}

impl TypedNode for FlattenedMapRecord {
    const KIND: &'static str = "flat_map";

    fn schema() -> NodeSchema {
        NodeSchema::for_type::<Self>(Self::kind().expect("valid KIND"))
            .with_deny_unknown_fields(true)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "variant", rename_all = "snake_case")]
enum RootTaggedRecord {
    Snapshot { version: u32, digest: String },
    Delta { base: u32, changed: Vec<String> },
}

impl TypedNode for RootTaggedRecord {
    const KIND: &'static str = "root_tagged";

    fn schema() -> NodeSchema {
        NodeSchema::for_type::<Self>(Self::kind().expect("valid KIND"))
            .with_deny_unknown_fields(true)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
enum UntaggedValue {
    Flag(bool),
    Metric(NestedMetric),
    Tags(Vec<String>),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct SelfRefTreeRecord {
    title: String,
    payload: UntaggedValue,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    next: Option<Box<SelfRefTreeRecord>>,
}

impl TypedNode for SelfRefTreeRecord {
    const KIND: &'static str = "self_tree";

    fn schema() -> NodeSchema {
        NodeSchema::for_type::<Self>(Self::kind().expect("valid KIND"))
    }
}

#[test]
fn node_schema_for_type_handles_tagged_enums_nested_containers_flatten_and_root_unions() {
    for (label, store, _dir) in test_stores() {
        store.register_typed_node::<CompositeRecord>().unwrap();
        store.register_typed_node::<FlattenedStateRecord>().unwrap();
        store.register_typed_node::<FlattenedMapRecord>().unwrap();
        store.register_typed_node::<RootTaggedRecord>().unwrap();
        store.register_typed_node::<SelfRefTreeRecord>().unwrap();
        store.set_enforce_registered_schemas(true).unwrap();
        let alice = Caller::new("human:alice");

        // Exercise every variant shape (internally/externally/adjacently tagged enums + Option,
        // nested struct, Vec<T>, BTreeMap<String, T>, tuple, recursive struct, and NodeKind).
        let samples = [
            CompositeRecord {
                r#type: "alpha".into(),
                target_kind: NodeKind::new("composite").unwrap(),
                lifecycle: LifecycleVariant::Queued { reason: None },
                prior_lifecycle: None,
                nullable_lifecycle: None,
                choice: ExternalChoice::Empty,
                opt_choice: None,
                action: AdjacentAction::Reset,
                opt_action: None,
                primary: NestedMetric { name: "p50".into(), samples: 10 },
                metrics: vec![],
                by_key: Default::default(),
                bounds: (0, "min".into()),
                outline: RecursiveOutline { heading: "root".into(), children: vec![] },
            },
            CompositeRecord {
                r#type: "beta".into(),
                target_kind: NodeKind::new("flat_state").unwrap(),
                lifecycle: LifecycleVariant::Accepted {
                    by: "human:alice".into(),
                    at_ms: 1_700_000_000,
                    revision: "r42".into(),
                },
                prior_lifecycle: Some(LifecycleVariant::Rejected {
                    by: "agent:w1".into(),
                    at_ms: 1_699_000_000,
                    note: Some("stale".into()),
                }),
                nullable_lifecycle: Some(LifecycleVariant::Queued {
                    reason: Some("recheck".into()),
                }),
                choice: ExternalChoice::Detail { code: 200, label: "ok".into() },
                opt_choice: Some(ExternalChoice::Pair(7, "items".into())),
                action: AdjacentAction::Patch { path: "/a/b".into(), force: true },
                opt_action: Some(AdjacentAction::Retry(3)),
                primary: NestedMetric { name: "p99".into(), samples: 250 },
                metrics: vec![
                    NestedMetric { name: "m1".into(), samples: 1 },
                    NestedMetric { name: "m2".into(), samples: 2 },
                ],
                by_key: std::collections::BTreeMap::from([
                    ("read".into(), NestedMetric { name: "r".into(), samples: 4 }),
                    ("write".into(), NestedMetric { name: "w".into(), samples: 9 }),
                ]),
                bounds: (99, "max".into()),
                outline: RecursiveOutline {
                    heading: "top".into(),
                    children: vec![RecursiveOutline {
                        heading: "child".into(),
                        children: vec![RecursiveOutline {
                            heading: "leaf".into(),
                            children: vec![],
                        }],
                    }],
                },
            },
            CompositeRecord {
                r#type: "gamma".into(),
                target_kind: NodeKind::new("root_tagged").unwrap(),
                lifecycle: LifecycleVariant::Rejected {
                    by: "human:alice".into(),
                    at_ms: 9,
                    note: None,
                },
                prior_lifecycle: None,
                nullable_lifecycle: None,
                choice: ExternalChoice::Count(12),
                opt_choice: Some(ExternalChoice::Empty),
                action: AdjacentAction::Retry(0),
                opt_action: Some(AdjacentAction::Reset),
                primary: NestedMetric { name: "p90".into(), samples: 5 },
                metrics: vec![],
                by_key: Default::default(),
                bounds: (1, "one".into()),
                outline: RecursiveOutline { heading: "solo".into(), children: vec![] },
            },
        ];
        for (idx, rec) in samples.iter().enumerate() {
            let id = format!("comp-{idx}");
            let stored = store.put_typed(&alice, Some(&id), rec).unwrap();
            assert_eq!(&stored.data, rec, "{label}: round-trip mismatch on {id}");
            assert_eq!(store.get_typed::<CompositeRecord>(&id).unwrap().unwrap().data, *rec);
            let op_id = format!("comp-op-{idx}");
            let op = CommitOp::put_typed_node(Some(op_id.clone()), "human:alice", rec).unwrap();
            store.commit_as(&alice, &[], &[op]).unwrap();
            assert_eq!(store.get_typed::<CompositeRecord>(&op_id).unwrap().unwrap().data, *rec);
        }

        // Reject structural violations deep inside tagged enums, nested structs, arrays, maps,
        // tuples, recursive children, and minLength/maxLength string bounds.
        let base_body = store.node_get("comp-1").unwrap().unwrap().body;
        type BodyMutator = fn(&mut serde_json::Value);
        let bad_mutations: &[(&str, BodyMutator)] = &[
            ("unknown internal tag", |b| b["lifecycle"] = json!({"state": "bogus"})),
            ("missing internal variant field", |b| {
                b["lifecycle"] = json!({"state": "accepted", "by": "human:alice", "at_ms": 1});
            }),
            ("bad Some(tagged) field type", |b| {
                b["prior_lifecycle"] = json!({"state": "rejected", "by": "a", "at_ms": "nope"});
            }),
            ("multi-key external enum", |b| {
                b["choice"] = json!({"Count": 1, "Empty": null});
            }),
            ("negative u32 in external enum", |b| b["choice"] = json!({"Count": -1})),
            ("bad tuple element in external enum", |b| {
                b["opt_choice"] = json!({"Pair": ["not_u32", "x"]});
            }),
            ("bad adjacent enum arg", |b| {
                b["action"] = json!({"mode": "patch", "arg": {"path": "/x"}});
            }),
            ("missing nested struct field", |b| b["primary"] = json!({"name": "only"})),
            ("wrong Vec<T> item type", |b| {
                b["metrics"] = json!([{"name": "ok", "samples": "bad"}]);
            }),
            ("wrong BTreeMap<String, T> value", |b| {
                b["by_key"] = json!({"read": {"name": "r", "samples": -5}});
            }),
            ("tuple arity overflow", |b| b["bounds"] = json!([1, "ok", "extra"])),
            ("bad recursive child", |b| {
                b["outline"]["children"][0]["heading"] = json!(42);
            }),
            ("minLength violation on NodeKind", |b| b["target_kind"] = json!("")),
            ("maxLength violation on NodeKind", |b| b["target_kind"] = json!("a".repeat(65))),
            ("unknown top-level field", |b| b["unexpected"] = json!(true)),
        ];
        for (case, mutate) in bad_mutations {
            let mut bad = base_body.clone();
            mutate(&mut bad);
            assert!(
                store
                    .node_put(
                        &alice,
                        NodePutReq {
                            id: None,
                            tags: vec!["composite".into()],
                            body: bad,
                            expected_version: None,
                        },
                    )
                    .is_err(),
                "{label}: malformed composite case '{case}' must be rejected"
            );
        }

        // Flattened struct + flattened internally-tagged enum under `deny_unknown_fields`:
        let flat = FlattenedStateRecord {
            label: "item".into(),
            meta: FlattenedMeta { author: "human:alice".into(), epoch: 3 },
            lifecycle: LifecycleVariant::Accepted {
                by: "human:alice".into(),
                at_ms: 100,
                revision: "rev1".into(),
            },
        };
        assert_eq!(store.put_typed(&alice, Some("flat-1"), &flat).unwrap().data, flat);
        // Smuggling a field from another variant or an undeclared field is rejected.
        assert!(store
            .node_patch(&alice, "flat-1", json!({"reason": "from-queued"}), None)
            .is_err());
        assert!(store.node_patch(&alice, "flat-1", json!({"rogue": 1}), None).is_err());

        // Flattened `BTreeMap<String, u32>` keeps typed dynamic keys valid while rejecting bad values.
        let fmap = FlattenedMapRecord {
            label: "counts".into(),
            counters: std::collections::BTreeMap::from([("hits".into(), 4), ("misses".into(), 1)]),
        };
        assert_eq!(store.put_typed(&alice, Some("fmap-1"), &fmap).unwrap().data, fmap);
        assert!(store.node_patch(&alice, "fmap-1", json!({"hits": "nan"}), None).is_err());

        // Root internally-tagged enum `TypedNode` (`oneOf` root without top-level `properties`).
        let snap = RootTaggedRecord::Snapshot { version: 2, digest: "abc".into() };
        let delta = RootTaggedRecord::Delta { base: 2, changed: vec!["x".into()] };
        assert_eq!(store.put_typed(&alice, Some("rt-1"), &snap).unwrap().data, snap);
        assert_eq!(store.put_typed(&alice, Some("rt-2"), &delta).unwrap().data, delta);
        assert!(store.node_patch(&alice, "rt-1", json!({"changed": ["smuggled"]}), None).is_err());
        assert!(store.node_patch(&alice, "rt-2", json!({"changed": [123]}), None).is_err());

        // Untagged enum + `#[serde(deny_unknown_fields)]` + self-recursive `Option<Box<Self>>`.
        let tree = SelfRefTreeRecord {
            title: "head".into(),
            payload: UntaggedValue::Metric(NestedMetric { name: "lat".into(), samples: 8 }),
            next: Some(Box::new(SelfRefTreeRecord {
                title: "tail".into(),
                payload: UntaggedValue::Tags(vec!["a".into(), "b".into()]),
                next: None,
            })),
        };
        assert_eq!(store.put_typed(&alice, Some("tree-1"), &tree).unwrap().data, tree);
        assert!(store.node_patch(&alice, "tree-1", json!({"payload": 99}), None).is_err());
        assert!(store.node_patch(&alice, "tree-1", json!({"extra": true}), None).is_err());
        assert!(store
            .node_patch(&alice, "tree-1", json!({"next": {"title": "bad", "payload": 42}}), None)
            .is_err());
        assert!(store
            .node_patch(&alice, "tree-1", json!({"next": {"payload": null}}), None)
            .is_err());

        // Draft 2020-12 schemas from `schemars::schema_for!` (`$defs`, `prefixItems`) also work.
        let raw_2020 = serde_json::to_value(schemars::schema_for!(CompositeRecord)).unwrap();
        let schema_2020 = NodeSchema::new(NodeKind::new("composite_v2").unwrap())
            .with_json_schema(raw_2020)
            .with_deny_unknown_fields(true);
        store.register_node_schema(schema_2020).unwrap();
        store
            .node_put(
                &alice,
                NodePutReq {
                    id: Some("comp-v2".into()),
                    tags: vec!["composite_v2".into()],
                    body: base_body,
                    expected_version: None,
                },
            )
            .unwrap();

        // Invalid root schemas (`type: []`, non-object `oneOf`, `not: true`, bad `minLength >
        // maxLength`, unresolvable `$ref`) fail closed at registration time.
        for bad_schema in [
            json!({"type": []}),
            json!({"type": "array", "items": {"type": "string"}}),
            json!({"oneOf": [{"type": "string"}, {"type": "integer"}]}),
            json!({"not": true}),
            json!({"type": "object", "properties": {"s": {"type": "string", "minLength": 5, "maxLength": 2}}}),
            json!({"type": "object", "properties": {"x": {"$ref": "#/$defs/Missing"}}}),
        ] {
            assert!(
                store
                    .register_node_schema(
                        NodeSchema::new(NodeKind::new("bad_schema").unwrap())
                            .with_json_schema(bad_schema.clone()),
                    )
                    .is_err(),
                "{label}: invalid schema {bad_schema} must fail registration"
            );
        }

        // `allOf` + `not` + nested `minLength`/`maxLength` (including multi-byte Unicode scalars).
        store
            .register_node_schema(
                NodeSchema::new(NodeKind::new("constrained").unwrap()).with_json_schema(json!({
                    "allOf": [
                        {
                            "type": "object",
                            "required": ["code"],
                            "properties": {
                                "code": {"type": "string", "minLength": 2, "maxLength": 4},
                                "labels": {
                                    "type": "array",
                                    "items": {"type": "string", "minLength": 1, "maxLength": 3}
                                }
                            }
                        },
                        {"not": {"required": ["forbidden"]}}
                    ]
                })),
            )
            .unwrap();
        store
            .node_put(
                &alice,
                NodePutReq {
                    id: Some("con-ok".into()),
                    tags: vec!["constrained".into()],
                    body: json!({"code": "αβ", "labels": ["ok", "λμν"]}),
                    expected_version: None,
                },
            )
            .unwrap();
        for bad_con in [
            json!({"code": "a"}),
            json!({"code": "abcde"}),
            json!({"code": "ok", "labels": [""]}),
            json!({"code": "ok", "labels": ["abcd"]}),
            json!({"code": "ok", "forbidden": 1}),
        ] {
            assert!(
                store
                    .node_put(
                        &alice,
                        NodePutReq {
                            id: None,
                            tags: vec!["constrained".into()],
                            body: bad_con.clone(),
                            expected_version: None,
                        },
                    )
                    .is_err(),
                "{label}: constrained violation {bad_con} must be rejected"
            );
        }
    }
}

#[test]
fn delete_reput_kind_swap_chained_backfill_and_schema_kind_guards() {
    use impromptu_store::GRAPH_KIND_PATTERN;

    // 1. Exported JsonSchema pattern matches `GRAPH_KIND_PATTERN` (no trailing `:` or `-`).
    assert_eq!(GRAPH_KIND_PATTERN, "^[a-z]([a-z0-9_.:-]*[a-z0-9_.])?$");
    let kind_schema = serde_json::to_value(schemars::schema_for!(NodeKind)).unwrap();
    assert_eq!(kind_schema["pattern"], json!(GRAPH_KIND_PATTERN));

    // 2. Mismatched `KIND` vs `schema().kind` is rejected by `put_typed` & `link_typed` even
    //    before any schema is registered on the store.
    #[derive(Serialize, Deserialize)]
    struct MismatchedNode {
        v: u32,
    }
    impl TypedNode for MismatchedNode {
        const KIND: &'static str = "kind_a";
        fn schema() -> NodeSchema {
            NodeSchema::new(NodeKind::new("kind_b").unwrap())
        }
    }
    struct MismatchedEdge;
    impl TypedEdge for MismatchedEdge {
        const KIND: &'static str = "edge_a";
        fn schema() -> EdgeSchema {
            EdgeSchema::new(
                EdgeKind::new("edge_b").unwrap(),
                std::iter::empty(),
                std::iter::empty(),
            )
        }
    }

    let store = in_memory_store();
    let alice = Caller::new("human:alice");
    assert!(store.put_typed(&alice, Some("m1"), &MismatchedNode { v: 1 }).is_err());
    assert!(store.link_typed::<MismatchedEdge>(&alice, "n1", &Handle::Node("n2".into())).is_err());

    // 3. Chained backfill rules (`a -> b` and `b -> c`) fail closed without mutating any edge.
    store.edge_put_kind(&alice, "s1", &Handle::Node("s2".into()), "hop_a").unwrap();
    store.edge_put_kind(&alice, "s1", &Handle::Node("s2".into()), "hop_b").unwrap();
    let chained = [
        EdgeBackfillRule::rename("hop_a", EdgeKind::new("hop_b").unwrap()),
        EdgeBackfillRule::rename("hop_b", EdgeKind::new("hop_c").unwrap()),
    ];
    assert!(store.backfill_typed_edges(&alice, &chained).is_err());
    assert_eq!(store.edge_list_kind(Some("s1"), None, Some("hop_a")).unwrap().len(), 1);
    assert_eq!(store.edge_list_kind(Some("s1"), None, Some("hop_b")).unwrap().len(), 1);

    // 4. Atomic `[DeleteNode, PutNode]` cannot swap an existing node's registered `NodeKind`
    //    across surviving edges, while same-kind replace and standalone delete succeed.
    store.register_schema_provider(&SyntheticPluginSchemas).unwrap();
    store
        .put_typed(
            &alice,
            Some("d1"),
            &DocRecord {
                title: "Original".into(),
                priority: 1,
                status: RecordStatus::Draft,
                summary: None,
            },
        )
        .unwrap();
    store
        .put_typed(&alice, Some("e1"), &EntryRecord { body: "ref".into(), seq_hint: 0 })
        .unwrap();
    store.link_typed::<CitesEdge>(&alice, "e1", &Handle::Node("d1".into())).unwrap();

    let smuggle = store.commit_as(
        &alice,
        &[],
        &[
            CommitOp::DeleteNode { id: "d1".into(), actor: "human:alice".into() },
            CommitOp::PutNode {
                id: Some("d1".into()),
                tags: vec!["entry".into()],
                owner: "human:alice".into(),
                body: json!({"body": "impostor", "seq_hint": 1}),
            },
        ],
    );
    assert!(smuggle.is_err(), "[DeleteNode, PutNode] kind swap must be rejected");
    assert_eq!(store.get_typed::<DocRecord>("d1").unwrap().unwrap().data.title, "Original");

    // Same-kind `[DeleteNode, PutNode]` remains permitted, as does standalone `DeleteNode`.
    store
        .commit_as(
            &alice,
            &[],
            &[
                CommitOp::DeleteNode { id: "d1".into(), actor: "human:alice".into() },
                CommitOp::PutNode {
                    id: Some("d1".into()),
                    tags: vec!["doc".into(), "status:active".into()],
                    owner: "human:alice".into(),
                    body: json!({"title": "Replaced", "priority": 2, "status": "active"}),
                },
            ],
        )
        .unwrap();
    assert_eq!(store.get_typed::<DocRecord>("d1").unwrap().unwrap().data.title, "Replaced");
    store.node_delete(&alice, "d1", None).unwrap();
    assert!(store.node_get("d1").unwrap().is_none());
}


