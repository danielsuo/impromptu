use impromptu_core::pkg::{
    PkgErrorCode, TrustRing, UiBlockCapabilities, UiBlockCardinality, UiBlockSpec, UiOfflineMode,
    UiRepresentationOffer, UiSlot, PARADIGM_FRAME_V1, PARADIGM_MODULE_V1, PARADIGM_VIEW_V1,
};
#[cfg(not(feature = "demo"))]
use impromptu_mobile::ffi::{
    imp_mobile_demo_reset, imp_mobile_demo_start, imp_mobile_demo_status, imp_mobile_demo_stop,
};
use impromptu_mobile::ffi::{imp_mobile_resolve_ui_fallback, imp_mobile_string_free};
use impromptu_mobile::{
    parse_policy_graph_schema_json, resolve_mobile_block_render, validate_mobile_ui_slot,
    verify_ui_bundle_dir, FallbackBannerCode, MobileRenderPlan, MobileRenderRequest,
    MobileRenderSurface, UiBundleFileEntry, UiBundleManifest, UiBundlePluginEntry,
    UI_BUNDLE_MANIFEST_FILE, UI_BUNDLE_SCHEMA_VERSION,
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{CStr, CString};
use std::fs;
use std::os::raw::c_char;

fn take_c_json(ptr: *mut c_char) -> Value {
    assert!(!ptr.is_null(), "expected non-null FFI JSON pointer");
    // SAFETY: `ptr` was allocated by `impromptu_mobile::ffi` and is NUL-terminated UTF-8.
    let raw = unsafe { CStr::from_ptr(ptr) }
        .to_str()
        .expect("FFI JSON UTF-8")
        .to_owned();
    // SAFETY: `ptr` has not been freed yet and came from `impromptu_mobile::ffi`.
    unsafe { imp_mobile_string_free(ptr) };
    serde_json::from_str(&raw).expect("parse FFI JSON")
}

fn sha256_hex(bytes: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(bytes);
    hex::encode(h.finalize())
}

fn race_block(include_tier1: bool, include_module: bool) -> UiBlockSpec {
    let mut representations = vec![UiRepresentationOffer {
        paradigm: PARADIGM_FRAME_V1.into(),
        min_version: 1,
        max_version: 1,
        required_features: vec![],
        optional_features: vec![],
        catalog_ids: vec![],
        display_modes: vec![],
        size_slots: vec![],
        offline: UiOfflineMode::OnlineOnly,
        entry: Some("ui/dist/board.js".into()),
        spec_ref: None,
        resource_uri: None,
    }];
    if include_module {
        representations.push(UiRepresentationOffer {
            paradigm: PARADIGM_MODULE_V1.into(),
            min_version: 1,
            max_version: 1,
            required_features: vec![],
            optional_features: vec![],
            catalog_ids: vec![],
            display_modes: vec![],
            size_slots: vec![],
            offline: UiOfflineMode::Interactive,
            entry: Some("ui/dist/index.js".into()),
            spec_ref: None,
            resource_uri: None,
        });
    }
    if include_tier1 {
        representations.push(UiRepresentationOffer {
            paradigm: PARADIGM_VIEW_V1.into(),
            min_version: 1,
            max_version: 1,
            required_features: vec![],
            optional_features: vec![],
            catalog_ids: vec![],
            display_modes: vec![],
            size_slots: vec![],
            offline: UiOfflineMode::Snapshot,
            entry: None,
            spec_ref: Some("ui/race.view.json".into()),
            resource_uri: None,
        });
    }
    UiBlockSpec {
        kind: "race.board".into(),
        title: "Race Board".into(),
        description: None,
        icon: None,
        cardinality: UiBlockCardinality::Multi,
        keep_alive_detached: false,
        drags: false,
        accepts: vec![],
        capabilities: UiBlockCapabilities::default(),
        params_schema: None,
        state_schema: None,
        representations,
        methods: vec![],
    }
}

#[cfg(not(feature = "demo"))]
#[test]
fn default_production_build_disables_embedded_demo_ffi_cleanly() {
    let cfg = CString::new(r#"{"bundled_db_path":"/tmp/x","app_support_dir":"/tmp/y","app_version":"0.0.1"}"#).unwrap();
    // SAFETY: `cfg` is a valid NUL-terminated C string for this call.
    let start_res = take_c_json(unsafe { imp_mobile_demo_start(cfg.as_ptr()) });
    assert_eq!(start_res["ok"], json!(false));
    assert!(
        start_res["error"]
            .as_str()
            .unwrap()
            .contains("disabled in production build"),
        "unexpected error: {start_res}"
    );
    assert_eq!(take_c_json(imp_mobile_demo_reset(1))["ok"], json!(false));
    assert_eq!(take_c_json(imp_mobile_demo_status(1))["ok"], json!(false));
    assert_eq!(take_c_json(imp_mobile_demo_stop(1))["ok"], json!(false));
}

#[test]
fn protocol_refs_package_requires_tier1_declarative_offer() {
    let slot = UiSlot {
        manifest: "ui/plugin.toml".into(),
        protocol_refs: vec!["race@1".into()],
        types_out: None,
        default_enabled: true,
        requires_tier1_fallback: None,
    };
    let err = validate_mobile_ui_slot(&slot, &[race_block(false, false)]).unwrap_err();
    assert_eq!(err.code, PkgErrorCode::SlotViolation);

    validate_mobile_ui_slot(&slot, &[race_block(true, false)]).unwrap();

    // Explicit `requires_tier1_fallback = false` with empty protocol_refs (e.g. computer.watch).
    let watch_slot = UiSlot {
        manifest: "ui/plugin.toml".into(),
        protocol_refs: vec![],
        types_out: None,
        default_enabled: true,
        requires_tier1_fallback: Some(false),
    };
    validate_mobile_ui_slot(&watch_slot, &[race_block(false, false)]).unwrap();
}

#[test]
fn direct_store_ios_renders_tier1_imp_view_and_never_mounts_frame() {
    let mut views = BTreeMap::new();
    views.insert(
        "race.board".into(),
        json!({
            "v": 1,
            "id": "race-board-view",
            "title": "Race Overview",
            "atoms": [{"kind": "kpi", "label": "Candidates", "value": 3}]
        }),
    );

    let plan = resolve_mobile_block_render(&MobileRenderRequest {
        surface: MobileRenderSurface::DirectStore,
        block: race_block(true, true),
        protocol_refs: vec!["race@1".into()],
        requires_tier1_fallback: None,
        scope_id: Some("ac_scope:race-1".into()),
        scope_protocol_ref: Some("race@1".into()),
        ring: TrustRing::Ring1a,
        tainted: false,
        supported_module_kinds: BTreeSet::new(),
        seeded_view_classes: views,
        ac_move_nodes: vec![],
    });

    match plan {
        MobileRenderPlan::Tier1Declarative {
            block_kind,
            paradigm,
            view_spec,
            banner,
            ..
        } => {
            assert_eq!(block_kind, "race.board");
            assert_eq!(paradigm, PARADIGM_VIEW_V1);
            assert_eq!(view_spec.unwrap()["id"], json!("race-board-view"));
            let b = banner.expect("expected direct-store downgrade banner");
            assert_eq!(b.code, FallbackBannerCode::DirectStoreTier1Fallback);
        }
        other => panic!("expected Tier1Declarative, got {other:?}"),
    }
}

#[test]
fn newer_protocol_ref_falls_back_to_ac_move_timeline_inspector_with_banner() {
    let nodes = vec![
        json!({
            "id": "ac_move:019b1000-0000-7000-8000-000000000002",
            "kind": "ac.move",
            "tags": ["ac.move"],
            "body": {
                "scope_id": "ac_scope:race-42",
                "protocol_ref": "race@2",
                "move_kind": "propose_candidate",
                "role": "solver",
                "observed": { "caller": "agent:worker1", "record_time_ms": 2000 },
                "payload": { "candidate": "b" }
            }
        }),
        json!({
            "id": "ac_move:019b1000-0000-7000-8000-000000000001",
            "kind": "ac.move",
            "tags": ["ac.move"],
            "body": {
                "scope_id": "ac_scope:race-42",
                "protocol_ref": "race@2",
                "move_kind": "open_race",
                "role": "coordinator",
                "observed": { "caller": "human:owner", "record_time_ms": 1000 },
                "payload": { "goal": "latency" }
            }
        }),
        // Unscoped (empty/missing scope_id) and other-scope records must never leak into expected scope.
        json!({
            "id": "ac_move:unscoped",
            "kind": "ac.move",
            "tags": ["ac.move"],
            "body": {
                "scope_id": "",
                "protocol_ref": "race@2",
                "move_kind": "leaked_unscoped",
                "role": "solver"
            }
        }),
        json!({
            "id": "ac_move:other-scope",
            "kind": "ac.move",
            "tags": ["ac.move"],
            "body": {
                "scope_id": "ac_scope:race-other",
                "protocol_ref": "race@2",
                "move_kind": "leaked_other_scope",
                "role": "solver"
            }
        }),
        // Prototype-polluted record must be ignored safely.
        json!({
            "id": "ac_move:evil",
            "kind": "ac.move",
            "body": { "__proto__": { "admin": true }, "scope_id": "ac_scope:race-42" }
        }),
    ];

    let plan = resolve_mobile_block_render(&MobileRenderRequest {
        surface: MobileRenderSurface::ZoneBWebHost {
            server_supports_frames: true,
        },
        block: race_block(true, true),
        protocol_refs: vec!["race@1".into()],
        requires_tier1_fallback: Some(true),
        scope_id: Some("ac_scope:race-42".into()),
        scope_protocol_ref: Some("race@2".into()),
        ring: TrustRing::Ring1a,
        tainted: false,
        supported_module_kinds: BTreeSet::from(["race.board".to_string()]),
        seeded_view_classes: BTreeMap::new(),
        ac_move_nodes: nodes,
    });

    match plan {
        MobileRenderPlan::AcMoveTimelineInspector {
            scope_id,
            banner,
            moves,
            ..
        } => {
            assert_eq!(scope_id.as_deref(), Some("ac_scope:race-42"));
            assert_eq!(banner.code, FallbackBannerCode::ProtocolVersionMismatch);
            assert!(banner.message.contains("race@2"));
            assert_eq!(moves.len(), 2);
            assert_eq!(moves[0].move_kind, "open_race");
            assert_eq!(moves[1].move_kind, "propose_candidate");
        }
        other => panic!("expected AcMoveTimelineInspector, got {other:?}"),
    }
}

#[test]
fn prototype_polluted_view_spec_and_tainted_module_degrade_safely() {
    let mut polluted = BTreeMap::new();
    polluted.insert(
        "race.board".into(),
        json!({ "v": 1, "constructor": { "prototype": {} } }),
    );
    let plan = resolve_mobile_block_render(&MobileRenderRequest {
        surface: MobileRenderSurface::ZoneBWebHost {
            server_supports_frames: false,
        },
        block: race_block(true, true),
        protocol_refs: vec!["race@1".into()],
        requires_tier1_fallback: Some(true),
        scope_id: Some("ac_scope:race-9".into()),
        scope_protocol_ref: Some("race@1".into()),
        ring: TrustRing::Ring1a,
        tainted: true,
        supported_module_kinds: BTreeSet::from(["race.board".to_string()]),
        seeded_view_classes: polluted,
        ac_move_nodes: vec![],
    });
    match plan {
        MobileRenderPlan::AcMoveTimelineInspector { banner, .. } => {
            assert_eq!(banner.code, FallbackBannerCode::CorruptViewSpecFallback);
        }
        other => panic!("expected CorruptViewSpecFallback, got {other:?}"),
    }

    // `requires_tier1_fallback = false` interactive block on DirectStore shows WebHostRequiredCard.
    let watch_plan = resolve_mobile_block_render(&MobileRenderRequest {
        surface: MobileRenderSurface::DirectStore,
        block: race_block(false, false),
        protocol_refs: vec![],
        requires_tier1_fallback: Some(false),
        scope_id: None,
        scope_protocol_ref: None,
        ring: TrustRing::Ring2,
        tainted: false,
        supported_module_kinds: BTreeSet::new(),
        seeded_view_classes: BTreeMap::new(),
        ac_move_nodes: vec![],
    });
    match watch_plan {
        MobileRenderPlan::WebHostRequiredCard { message, .. } => {
            assert_eq!(message, "Open in web host for interactive view");
        }
        other => panic!("expected WebHostRequiredCard, got {other:?}"),
    }
}

#[test]
fn ffi_resolve_ui_fallback_and_zero_dep_bundle_verify_work_without_demo() {
    let req_json = serde_json::to_string(&MobileRenderRequest {
        surface: MobileRenderSurface::DirectStore,
        block: race_block(true, false),
        protocol_refs: vec!["race@1".into()],
        requires_tier1_fallback: Some(true),
        scope_id: Some("ac_scope:race-7".into()),
        scope_protocol_ref: Some("race@2".into()),
        ring: TrustRing::Ring2,
        tainted: false,
        supported_module_kinds: BTreeSet::new(),
        seeded_view_classes: BTreeMap::from([(
            "race.board".into(),
            json!({"v": 1, "title": "Race v1", "atoms": []}),
        )]),
        ac_move_nodes: vec![],
    })
    .unwrap();
    let c_req = CString::new(req_json).unwrap();
    // SAFETY: `c_req` is NUL-terminated UTF-8.
    let out = take_c_json(unsafe { imp_mobile_resolve_ui_fallback(c_req.as_ptr()) });
    assert_eq!(out["ok"], json!(true));
    assert_eq!(out["plan"]["tier"], json!("tier1_declarative"));
    assert_eq!(
        out["plan"]["banner"]["code"],
        json!("protocol_version_mismatch")
    );

    // Prototype key rejected over FFI.
    let evil = CString::new(r#"{"__proto__":{}}"#).unwrap();
    // SAFETY: `evil` is NUL-terminated UTF-8.
    let evil_out = take_c_json(unsafe { imp_mobile_resolve_ui_fallback(evil.as_ptr()) });
    assert_eq!(evil_out["ok"], json!(false));

    // Zero-dep UI bundle verification works without `impromptu_ui`.
    let tmp = tempfile::tempdir().unwrap();
    let bundle_dir = tmp.path().join("ui-bundle");
    fs::create_dir_all(bundle_dir.join("ui/dist")).unwrap();
    let theme = b":root { --imp-bg: #fff; }\n";
    let theme_sha = sha256_hex(theme);
    let theme_sha16 = &theme_sha[..16];
    let rec = format!(
        "ui/theme.css\0{theme_sha}\0{theme_sha16}\0{}\0{}\0text/css\n",
        theme.len(),
        theme.len()
    );
    let am_hash = sha256_hex(rec.as_bytes())[..16].to_string();
    let am_bytes = serde_json::to_vec_pretty(&json!({
        "schema_version": 1,
        "asset_manifest_hash": am_hash,
        "ui_version": am_hash,
        "theme_bootstrap": "",
        "assets": {
            "ui/theme.css": {
                "sha256": theme_sha,
                "sha16": theme_sha16,
                "bytes": theme.len(),
                "gzip_bytes": theme.len(),
                "mime": "text/css"
            }
        }
    }))
    .unwrap();
    let mut files = BTreeMap::new();
    let html_bytes = b"<!doctype html><html><head><title>Impromptu</title></head><body></body></html>\n";
    for (rel, bytes) in [
        ("ui/dist/asset_manifest.json", am_bytes.as_slice()),
        ("ui/dist/theme.css", theme.as_slice()),
        ("ui/dist/index.html", html_bytes.as_slice()),
    ] {
        files.insert(
            rel.to_string(),
            UiBundleFileEntry {
                bytes: bytes.len() as u64,
                sha256: sha256_hex(bytes),
            },
        );
        fs::write(bundle_dir.join(rel), bytes).unwrap();
    }
    let manifest = UiBundleManifest {
        asset_manifest_hash: am_hash,
        files,
        key_id: None,
        min_app_version: "0.0.1".into(),
        plugins: BTreeMap::<String, UiBundlePluginEntry>::new(),
        schema_version: UI_BUNDLE_SCHEMA_VERSION,
        signature: None,
        ui_version: "0.0.1-test".into(),
    };
    fs::write(
        bundle_dir.join(UI_BUNDLE_MANIFEST_FILE),
        serde_json::to_vec_pretty(&manifest).unwrap(),
    )
    .unwrap();
    let verified = verify_ui_bundle_dir(&bundle_dir, Some("0.0.1"), None).unwrap();
    assert_eq!(verified.ui_version, "0.0.1-test");

    // Policy graph_schema JSON parsing works with zero plugin links.
    let schema = parse_policy_graph_schema_json(
        r#"{"enforce_registered_schemas":true,"nodes":[{"kind":"ac.move"}],"edges":[]}"#,
    )
    .unwrap();
    assert!(schema.node_kinds.contains("ac.move"));
}
