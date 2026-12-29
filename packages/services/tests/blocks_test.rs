//! Behavioral tests for `impromptu_services::blocks` (`TrustRing`, `BrowserTrust`,
//! strict `[[ui.blocks]]` parsing/validation, legacy `[[widgets]]` adapter,
//! fail-closed Stage-A filtering, and all 6 first-party UI plugin manifests).

use impromptu_core::plugin::{parse_plugin_manifest_str, WidgetDecl, WidgetMode};
use impromptu_services::blocks::{
    adapt_legacy_widget, adapt_legacy_widgets, clamp_tainted_manifest, filter_block_stage_a,
    filter_blocks_stage_a, is_paradigm_allowed, parse_ui_blocks_toml, plugin_block_prefix,
    validate_block_decls, AffordanceAsyncMode, AffordanceFallback, BlockCardinality,
    BlockKindDecl, BrowserTrust, CapabilityManifest, DisplayMode, InterruptClass,
    MethodOfflineMode, MethodVisibility, OfflineMode, SizeSlot, StageAFilter, TrustRing,
    LEGACY_WIDGET_TRUST, PARADIGM_A2UI_V1, PARADIGM_DOC_V1, PARADIGM_FRAME_V1,
    PARADIGM_MARKDOWN_V1, PARADIGM_MCP_APP, PARADIGM_MODULE_V1, PARADIGM_STREAM_BYTES_V1,
    PARADIGM_STREAM_PTY_V1, PARADIGM_VIEW_V1,
};
use impromptu_services::PrincipalRole;
use impromptu_core::tool::DoorClass;
use serde_json::json;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

fn find_repo_root(base: &Path, depth: usize) -> Option<PathBuf> {
    if base.join("packages/workbench/plugin.toml").is_file()
        && base.join("packages/swarm/plugin.toml").is_file()
    {
        return Some(base.to_path_buf());
    }
    if depth == 0 {
        return None;
    }
    for entry in std::fs::read_dir(base).ok()?.flatten() {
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
    if let Some(root) = manifest_dir.parent().and_then(Path::parent) {
        if root.join("packages/workbench/plugin.toml").is_file() {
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
    panic!("could not locate workspace packages/*/plugin.toml");
}

fn has_code(errs: &[impromptu_services::blocks::BlockManifestError], code: &str) -> bool {
    errs.iter().any(|e| e.code == code)
}

#[test]
fn trust_ring_maps_to_strict_two_tier_browser_trust_and_wire_slugs() {
    let cases = [
        (TrustRing::Ring0, "ring0", BrowserTrust::FirstParty, false, false, false),
        (TrustRing::Ring1a, "ring1a", BrowserTrust::FirstParty, true, true, false),
        (TrustRing::Ring1b, "ring1b", BrowserTrust::FirstParty, true, true, false),
        (TrustRing::Ring2, "ring2", BrowserTrust::Sandboxed, true, false, false),
        (TrustRing::Ring3a, "ring3a", BrowserTrust::Sandboxed, true, false, false),
        (TrustRing::Ring3b, "ring3b", BrowserTrust::Sandboxed, true, false, true),
    ];
    for (ring, slug, trust, domain_ok, module_ok, tainted) in cases {
        assert_eq!(ring.as_str(), slug);
        assert_eq!(serde_json::to_value(ring).unwrap(), json!(slug));
        assert_eq!(serde_json::from_value::<TrustRing>(json!(slug)).unwrap(), ring);
        assert_eq!(ring.browser_trust(), trust);
        assert_eq!(BrowserTrust::from(ring), trust);
        assert_eq!(ring.allows_domain_blocks(), domain_ok);
        assert_eq!(ring.allows_same_origin_module(), module_ok);
        assert_eq!(ring.is_tainted_by_default(), tainted);
    }
    assert_eq!(serde_json::to_value(BrowserTrust::FirstParty).unwrap(), json!("first-party"));
    assert_eq!(serde_json::to_value(BrowserTrust::Sandboxed).unwrap(), json!("sandboxed"));
    assert_eq!(LEGACY_WIDGET_TRUST, BrowserTrust::Sandboxed);
}

#[test]
fn parses_canonical_spec_manifest_with_sibling_ui_sections_and_schemas() {
    let raw = r#"
name = "my-notes"
rpc_version = 1

[ui]
entry = "ui/dist/index.js"

[ui.omnibox]
enabled = true

[[ui.pages]]
id = "notes"
title = "Notes"
widget = "my_notes.viewer"

[[ui.layouts]]
id = "notes"
title = "Notes"

[[ui.chrome]]
id = "notes"
region = "bottom-nav"
order = 60

[[ui.attachment_sources]]
id = "snippets"
label = "Snippets"

[[ui.blocks]]
kind = "my_notes.viewer"
title = "Notes Viewer"
description = "Inspect and pin Markdown notes."
icon = "book-open"
cardinality = "multi"
keep_alive_detached = false
drags = true
accepts = ["text/markdown", "knowledge"]

[ui.blocks.params_schema]
type = "object"
additionalProperties = false

[ui.blocks.capabilities]
capabilities = ["state.read", "ui.select", "plugin.action:my_notes.viewer.pin"]
reads = ["kind:knowledge"]
writes = []

[[ui.blocks.representations]]
paradigm = "imp.frame@1"
min_version = 1
max_version = 1
display_modes = ["pane", "drawer", "float", "fullscreen"]
offline = "online_only"
entry = "ui/dist/viewer.js"

[[ui.blocks.representations]]
paradigm = "imp.markdown@1"
min_version = 1
max_version = 2
display_modes = ["pane", "inline", "drawer"]
size_slots = ["sm", "md", "lg"]
offline = "snapshot"
spec_ref = "ui/specs/viewer.md"

[[ui.blocks.representations]]
paradigm = "imp.future_canvas@3"
min_version = 1
max_version = 1
offline = "snapshot"

[[ui.blocks.methods]]
name = "get_summary"
door = "read"

[[ui.blocks.methods]]
name = "pin"
door = "two_way"
visibility = ["model", "app", "user"]
idempotent = true
offline = "queueable"

[[ui.blocks.methods]]
name = "purge"
door = "one_way"
confirm_style = "sheet"
prompt_lock = true

[[ui.blocks.affordances]]
name = "review_section"
description = "Ask the human to comment on or accept a document section."
required_paradigms = ["imp.frame@1"]
required_modalities = ["keyboard", "semantic_text"]
fallback = "markdown_prompt"
async_mode = "inbox"
min_role = "member"
interrupt_class = "parkable"

[[ui.blocks]]
kind = "my_notes.aggregator"
title = "Headless Aggregator"
cardinality = "singleton_per_target"
"#;

    assert_eq!(plugin_block_prefix("my-notes"), "my_notes");
    let blocks = parse_ui_blocks_toml("my-notes", raw, TrustRing::Ring2)
        .expect("canonical manifest with sibling [ui] tables should parse");
    assert_eq!(blocks.len(), 2);

    let viewer = &blocks[0];
    assert_eq!(viewer.kind, "my_notes.viewer");
    assert_eq!(viewer.cardinality, BlockCardinality::Multi);
    assert!(viewer.drags);
    assert_eq!(viewer.representations.len(), 3);
    assert_eq!(viewer.methods.len(), 3);
    assert_eq!(viewer.methods[0].door, DoorClass::Read);
    assert_eq!(
        viewer.methods[0].visibility,
        vec![MethodVisibility::Model, MethodVisibility::App]
    );
    assert_eq!(viewer.methods[0].offline, MethodOfflineMode::OnlineOnly);
    assert_eq!(viewer.methods[1].door, DoorClass::TwoWay);
    assert_eq!(viewer.methods[1].offline, MethodOfflineMode::Queueable);
    assert_eq!(viewer.methods[2].door, DoorClass::OneWay);
    assert!(viewer.methods[2].prompt_lock);

    let aff = &viewer.affordances[0];
    assert_eq!(aff.fallback, AffordanceFallback::MarkdownPrompt);
    assert_eq!(aff.async_mode, AffordanceAsyncMode::Inbox);
    assert_eq!(aff.min_role, Some(PrincipalRole::Member));
    assert_eq!(aff.interrupt_class, InterruptClass::Parkable);

    assert_eq!(blocks[1].cardinality, BlockCardinality::SingletonPerTarget);
    assert!(blocks[1].representations.is_empty());

    // Absence of [ui] or [[ui.blocks]] returns Ok(empty).
    assert!(parse_ui_blocks_toml("my-notes", "name = \"my-notes\"\n", TrustRing::Ring2)
        .unwrap()
        .is_empty());
    assert!(parse_ui_blocks_toml("my-notes", "[ui]\nentry = \"ui/dist/index.js\"\n", TrustRing::Ring2)
        .unwrap()
        .is_empty());
}

#[test]
fn rejects_unknown_fields_self_asserted_trust_and_legacy_ui_widgets() {
    for bad in [
        "[[ui.blocks]]\nkind = \"demo.a\"\ntitle = \"A\"\ntrust = \"first-party\"\n",
        "[[ui.blocks]]\nkind = \"demo.a\"\ntitle = \"A\"\nring = \"ring1a\"\n",
        "[[ui.blocks]]\nkind = \"demo.a\"\ntitle = \"A\"\nextra = 1\n",
        "[[ui.blocks]]\nkind = \"demo.a\"\ntitle = \"A\"\n[ui.blocks.capabilities]\nunknown = true\n",
        "[[ui.blocks]]\nkind = \"demo.a\"\ntitle = \"A\"\n[[ui.blocks.representations]]\nparadigm = \"imp.view@1\"\nmin_version = 1\nmax_version = 1\noffline = \"snapshot\"\nbogus = 1\n",
        "[[ui.blocks]]\nkind = \"demo.a\"\ntitle = \"A\"\n[[ui.blocks.methods]]\nname = \"m\"\ndoor = \"two-way\"\n",
        "[[ui.blocks]]\nkind = \"demo.a\"\ntitle = \"A\"\n[[ui.blocks.methods]]\nname = \"m\"\ndoor = \"admin\"\n",
        "[[ui.blocks]]\nkind = \"demo.a\"\ntitle = \"A\"\n[[ui.blocks.methods]]\nname = \"m\"\ndoor = \"read\"\nextra = true\n",
        "[[ui.blocks]]\nkind = \"demo.a\"\ntitle = \"A\"\n[[ui.blocks.affordances]]\nname = \"r\"\ndescription = \"d\"\nfallback = \"form\"\nasync_mode = \"inbox\"\ninterrupt_class = \"parkable\"\nextra = true\n",
        "[ui]\nblocks = \"not-an-array\"\n",
    ] {
        let errs = parse_ui_blocks_toml("demo", bad, TrustRing::Ring2)
            .expect_err(&format!("expected schema rejection for:\n{bad}"));
        assert!(has_code(&errs, "invalid_block_schema"), "bad={bad} errs={errs:?}");
    }

    for legacy in [
        "[ui]\nwidgets = [\"demo.a\"]\n",
        "[[ui.widgets]]\nid = \"demo.a\"\nkind = \"demo.a\"\n",
    ] {
        let errs = parse_ui_blocks_toml("demo", legacy, TrustRing::Ring1a).unwrap_err();
        assert!(has_code(&errs, "legacy_ui_widgets"), "errs={errs:?}");
    }
}

#[test]
fn rejects_ownership_duplicates_versions_paths_and_ring0() {
    // Ring 0 cannot declare domain blocks.
    let errs = parse_ui_blocks_toml(
        "core",
        "[[ui.blocks]]\nkind = \"core.x\"\ntitle = \"X\"\n",
        TrustRing::Ring0,
    )
    .unwrap_err();
    assert!(has_code(&errs, "ring_forbids_blocks"), "{errs:?}");

    // Unowned prefix (including unnormalized hyphen when plugin is `my-notes`).
    for kind in ["other.card", "my-notes.card", "workbench.settings"] {
        let raw = format!("[[ui.blocks]]\nkind = \"{kind}\"\ntitle = \"C\"\n");
        let errs = parse_ui_blocks_toml("my-notes", &raw, TrustRing::Ring2).unwrap_err();
        assert!(has_code(&errs, "unowned_kind_prefix"), "kind={kind} errs={errs:?}");
    }

    // Invalid kind syntax & proto segment.
    for kind in ["nodot", "my_notes.", "my_notes.Bad", "my_notes.constructor", "my_notes.a.b"] {
        let raw = format!("[[ui.blocks]]\nkind = \"{kind}\"\ntitle = \"C\"\n");
        let errs = parse_ui_blocks_toml("my-notes", &raw, TrustRing::Ring2).unwrap_err();
        assert!(has_code(&errs, "invalid_kind"), "kind={kind} errs={errs:?}");
    }

    // Duplicate kinds.
    let dup = "[[ui.blocks]]\nkind = \"demo.a\"\ntitle = \"A\"\n[[ui.blocks]]\nkind = \"demo.a\"\ntitle = \"B\"\n";
    assert!(has_code(&parse_ui_blocks_toml("demo", dup, TrustRing::Ring2).unwrap_err(), "duplicate_kind"));

    // Version bounds: min_version == 0 or min_version > max_version.
    for (lo, hi) in [(0, 1), (0, 0), (2, 1)] {
        let raw = format!(
            "[[ui.blocks]]\nkind = \"demo.a\"\ntitle = \"A\"\n[[ui.blocks.representations]]\nparadigm = \"imp.view@1\"\nmin_version = {lo}\nmax_version = {hi}\noffline = \"snapshot\"\n"
        );
        let errs = parse_ui_blocks_toml("demo", &raw, TrustRing::Ring2).unwrap_err();
        assert!(has_code(&errs, "invalid_version_range"), "({lo},{hi}) errs={errs:?}");
    }

    // Invalid/traversal entry & spec_ref.
    for bad_path in [
        "",
        "/etc/passwd",
        "../secret.js",
        "ui/../secret.js",
        "ui/./a.js",
        "ui/.hidden.js",
        "ui//a.js",
        "ui/dist/",
        "ui\\dist\\a.js",
        "https://evil.example/a.js",
        "ui/dist/a.js?x=1",
        "ui/dist/%2e%2e/a.js",
        "ui/__proto__/a.js",
    ] {
        let escaped = bad_path.replace('\\', "\\\\");
        let raw_entry = format!(
            "[[ui.blocks]]\nkind = \"demo.a\"\ntitle = \"A\"\n[[ui.blocks.representations]]\nparadigm = \"imp.frame@1\"\nmin_version = 1\nmax_version = 1\noffline = \"online_only\"\nentry = \"{escaped}\"\n"
        );
        let errs = parse_ui_blocks_toml("demo", &raw_entry, TrustRing::Ring2).unwrap_err();
        assert!(has_code(&errs, "invalid_entry"), "entry={bad_path} errs={errs:?}");

        let raw_spec = format!(
            "[[ui.blocks]]\nkind = \"demo.a\"\ntitle = \"A\"\n[[ui.blocks.representations]]\nparadigm = \"imp.view@1\"\nmin_version = 1\nmax_version = 1\noffline = \"snapshot\"\nspec_ref = \"{escaped}\"\n"
        );
        let errs = parse_ui_blocks_toml("demo", &raw_spec, TrustRing::Ring2).unwrap_err();
        assert!(has_code(&errs, "invalid_spec_ref"), "spec_ref={bad_path} errs={errs:?}");
    }

    // imp.frame@1 requires entry and offline = "online_only"; resource_uri must be ui://.
    let bad_frame = "[[ui.blocks]]\nkind = \"demo.a\"\ntitle = \"A\"\n[[ui.blocks.representations]]\nparadigm = \"imp.frame@1\"\nmin_version = 1\nmax_version = 1\noffline = \"interactive\"\nresource_uri = \"https://evil.example/x\"\n";
    let errs = parse_ui_blocks_toml("demo", bad_frame, TrustRing::Ring2).unwrap_err();
    assert!(has_code(&errs, "missing_entry"), "{errs:?}");
    assert!(has_code(&errs, "invalid_offline_mode"), "{errs:?}");
    assert!(has_code(&errs, "invalid_resource_uri"), "{errs:?}");

    // Method offline/confirm_style and affordance approval/min_role checks.
    let bad_meta = r#"
[[ui.blocks]]
kind = "demo.a"
title = "A"
[[ui.blocks.methods]]
name = "nuke"
door = "one_way"
idempotent = true
offline = "queueable"
[[ui.blocks.methods]]
name = "peek"
door = "read"
confirm_style = "sheet"
[[ui.blocks.affordances]]
name = "approve"
description = "Spoof approval"
fallback = "form"
async_mode = "inbox"
min_role = "agent"
interrupt_class = "urgent"
"#;
    let errs = parse_ui_blocks_toml("demo", bad_meta, TrustRing::Ring2).unwrap_err();
    assert!(has_code(&errs, "invalid_method_offline"), "{errs:?}");
    assert!(has_code(&errs, "invalid_confirm_style"), "{errs:?}");
    assert!(has_code(&errs, "forbidden_affordance"), "{errs:?}");
    assert!(has_code(&errs, "invalid_min_role"), "{errs:?}");
}

#[test]
fn enforces_capability_syntax_and_non_ring1_restrictions() {
    for bad_cap in ["", "ui.exec", "state.read:", "state.read:__proto__", "state.read:foo*", "fs.write"] {
        let raw = format!(
            "[[ui.blocks]]\nkind = \"demo.a\"\ntitle = \"A\"\n[ui.blocks.capabilities]\ncapabilities = [\"{bad_cap}\"]\n"
        );
        let errs = parse_ui_blocks_toml("demo", &raw, TrustRing::Ring1a).unwrap_err();
        assert!(has_code(&errs, "invalid_capability"), "cap={bad_cap} errs={errs:?}");
    }

    let privileged_cases = [
        "capabilities = [\"agent.spawn\"]",
        "capabilities = [\"shell\"]",
        "capabilities = [\"plugin.action\"]",
        "capabilities = [\"plugin.action:*\"]",
        "capabilities = [\"plugin.action:demo:*\"]",
        "capabilities = [\"state.read:*\"]\nreads = [\"notes\"]",
        "capabilities = [\"state.read:notes:*\"]\nreads = [\"notes\"]",
        "capabilities = [\"state.read\"]",
        "capabilities = [\"state.read\"]\nreads = []",
        "capabilities = [\"state.read\"]\nreads = [\"*\"]",
        "capabilities = [\"state.read\"]\nreads = [\"notes:*\"]",
        "capabilities = [\"state.write\"]\nwrites = []",
        "capabilities = [\"state.write\"]\nwrites = [\"*\"]",
        "capabilities = [\"state.write\"]\nwrites = [\"notes:*\"]",
    ];
    for cap_toml in privileged_cases {
        let raw = format!(
            "[[ui.blocks]]\nkind = \"demo.a\"\ntitle = \"A\"\n[ui.blocks.capabilities]\n{cap_toml}\n"
        );
        assert!(
            parse_ui_blocks_toml("demo", &raw, TrustRing::Ring1a).is_ok(),
            "Ring1a should permit {cap_toml}"
        );
        assert!(
            parse_ui_blocks_toml("demo", &raw, TrustRing::Ring1b).is_ok(),
            "Ring1b should permit {cap_toml}"
        );
        for ring in [TrustRing::Ring2, TrustRing::Ring3a, TrustRing::Ring3b] {
            let errs = parse_ui_blocks_toml("demo", &raw, ring)
                .expect_err(&format!("{ring:?} must reject {cap_toml}"));
            assert!(has_code(&errs, "capability_denied"), "{ring:?} {cap_toml} -> {errs:?}");
        }
    }

    let clamped = clamp_tainted_manifest(
        &CapabilityManifest {
            capabilities: vec!["ui.read".into(), "ui.navigate".into(), "state.read:notes".into(), "state.write:notes".into()],
            reads: Some(vec!["notes".into()]),
            writes: Some(vec!["notes".into()]),
            tainted: None,
        },
        true,
    );
    assert_eq!(clamped.capabilities, vec!["ui.read", "state.read:notes"]);
    assert_eq!(clamped.writes, None);
    assert_eq!(clamped.tainted, Some(true));
}

#[test]
fn stage_a_filter_enforces_ring_matrix_taint_streams_device_and_role() {
    let raw = r#"
[[ui.blocks]]
kind = "demo.multi"
title = "Multi"

[ui.blocks.capabilities]
capabilities = ["ui.read", "ui.navigate", "state.read", "state.write", "plugin.action:demo.multi.edit"]
reads = ["kind:note"]
writes = ["kind:note"]

[[ui.blocks.representations]]
paradigm = "imp.module@1"
min_version = 1
max_version = 1
offline = "interactive"
entry = "ui/dist/index.js"

[[ui.blocks.representations]]
paradigm = "imp.frame@1"
min_version = 1
max_version = 1
offline = "online_only"
entry = "ui/dist/frame.js"

[[ui.blocks.representations]]
paradigm = "mcp.app@2026-01-26"
min_version = 1
max_version = 1
offline = "online_only"
resource_uri = "ui://demo/app"

[[ui.blocks.representations]]
paradigm = "imp.stream.pty@1"
min_version = 1
max_version = 1
offline = "online_only"

[[ui.blocks.representations]]
paradigm = "imp.stream.bytes@1"
min_version = 1
max_version = 1
offline = "online_only"

[[ui.blocks.representations]]
paradigm = "imp.doc@1"
min_version = 1
max_version = 1
offline = "interactive"

[[ui.blocks.representations]]
paradigm = "imp.view@1"
min_version = 1
max_version = 1
offline = "interactive"

[[ui.blocks.representations]]
paradigm = "imp.markdown@1"
min_version = 1
max_version = 1
offline = "snapshot"

[[ui.blocks.representations]]
paradigm = "a2ui@1"
min_version = 1
max_version = 1
offline = "snapshot"

[[ui.blocks.representations]]
paradigm = "imp.future@9"
min_version = 1
max_version = 1
offline = "snapshot"

[[ui.blocks.methods]]
name = "read_note"
door = "read"

[[ui.blocks.methods]]
name = "edit_note"
door = "two_way"

[[ui.blocks.methods]]
name = "delete_note"
door = "one_way"

[[ui.blocks.affordances]]
name = "comment"
description = "Comment on note"
fallback = "form"
async_mode = "inbox"
min_role = "member"
interrupt_class = "parkable"

[[ui.blocks.affordances]]
name = "owner_review"
description = "Owner-only review"
fallback = "form"
async_mode = "inbox"
min_role = "owner"
interrupt_class = "urgent"
"#;

    let parsed = parse_ui_blocks_toml("demo", raw, TrustRing::Ring2).unwrap();
    let block = &parsed[0];
    let ids = |b: &BlockKindDecl| -> Vec<String> {
        b.representations.iter().map(|r| r.paradigm.clone()).collect()
    };

    // Ring 0 strips everything.
    assert!(filter_blocks_stage_a(&parsed, &StageAFilter::for_ring(TrustRing::Ring0)).is_empty());

    // Ring 1a/1b keeps all offers including imp.module@1, streams, and unknown future IDs.
    for ring in [TrustRing::Ring1a, TrustRing::Ring1b] {
        let f = filter_block_stage_a(block, &StageAFilter::for_ring(ring));
        assert_eq!(f.representations.len(), 10);
        assert_eq!(f.methods.len(), 3);
    }

    // Ring 2 & Ring 3a strip imp.module@1, ungranted streams, and unknown future paradigms (OD-5(A)).
    for ring in [TrustRing::Ring2, TrustRing::Ring3a] {
        let f = filter_block_stage_a(block, &StageAFilter::for_ring(ring));
        assert_eq!(
            ids(&f),
            vec![
                PARADIGM_FRAME_V1,
                PARADIGM_MCP_APP,
                PARADIGM_DOC_V1,
                PARADIGM_VIEW_V1,
                PARADIGM_MARKDOWN_V1,
                PARADIGM_A2UI_V1,
            ]
        );
        assert_eq!(f.methods.len(), 3);

        let mut with_streams = StageAFilter::for_ring(ring);
        with_streams.allow_streams = true;
        let fs = filter_block_stage_a(block, &with_streams);
        assert!(ids(&fs).contains(&PARADIGM_STREAM_PTY_V1.to_string()));
        assert!(ids(&fs).contains(&PARADIGM_STREAM_BYTES_V1.to_string()));
        assert!(!ids(&fs).contains(&PARADIGM_MODULE_V1.to_string()));
        assert!(!is_paradigm_allowed("imp.module@2", &with_streams));
    }

    // Ring 3b is strictly declarative-only + tainted + read-only even if caller sets allow_streams.
    let mut r3b = StageAFilter::for_ring(TrustRing::Ring3b);
    r3b.allow_streams = true;
    r3b.tainted = false;
    let f3b = filter_block_stage_a(block, &r3b);
    assert_eq!(
        ids(&f3b),
        vec![PARADIGM_DOC_V1, PARADIGM_VIEW_V1, PARADIGM_MARKDOWN_V1, PARADIGM_A2UI_V1]
    );
    assert_eq!(f3b.capabilities.tainted, Some(true));
    assert_eq!(f3b.capabilities.capabilities, vec!["ui.read", "state.read"]);
    assert_eq!(f3b.capabilities.writes, None);
    assert_eq!(
        f3b.methods.iter().map(|m| m.name.as_str()).collect::<Vec<_>>(),
        vec!["read_note"]
    );

    // Read-only device + Member role + operator paradigm ceiling.
    let mut scoped = StageAFilter::for_ring(TrustRing::Ring2);
    scoped.read_only_device = true;
    scoped.principal_role = Some(PrincipalRole::Member);
    scoped.allowed_paradigms = Some(BTreeSet::from([PARADIGM_VIEW_V1.to_string()]));
    let f_scoped = filter_block_stage_a(block, &scoped);
    assert_eq!(ids(&f_scoped), vec![PARADIGM_VIEW_V1]);
    assert_eq!(f_scoped.capabilities.writes, None);
    assert_eq!(
        f_scoped.capabilities.capabilities,
        vec!["ui.read", "ui.navigate", "state.read"]
    );
    assert_eq!(f_scoped.methods.len(), 1);
    assert_eq!(
        f_scoped.affordances.iter().map(|a| a.name.as_str()).collect::<Vec<_>>(),
        vec!["comment"]
    );

    // Direct validation accepts Ring 1a approve affordance; Stage-A strips it on read-only/tainted.
    let approve_raw = "[[ui.blocks]]\nkind = \"demo.gate\"\ntitle = \"Gate\"\n[[ui.blocks.affordances]]\nname = \"approve\"\ndescription = \"Approve\"\nfallback = \"form\"\nasync_mode = \"inbox\"\nmin_role = \"owner\"\ninterrupt_class = \"urgent\"\n";
    let gate = parse_ui_blocks_toml("demo", approve_raw, TrustRing::Ring1a).unwrap();
    assert!(validate_block_decls("demo", &gate, TrustRing::Ring1a).is_ok());
    let mut ro = StageAFilter::for_ring(TrustRing::Ring1a);
    ro.read_only_device = true;
    assert!(filter_block_stage_a(&gate[0], &ro).affordances.is_empty());
}

#[test]
fn adapts_legacy_widgets_read_only_as_sandboxed() {
    let mod_w = WidgetDecl {
        kind: "my-notes-panel".into(),
        title: "My Notes".into(),
        mode: Some(WidgetMode::Module),
        entry: Some("ui/dist/widget.js".into()),
        tables: vec!["notes".into(), "notes".into()],
        ..WidgetDecl::default()
    };
    let spec_w = WidgetDecl {
        kind: "summary".into(),
        title: String::new(),
        mode: Some(WidgetMode::Spec),
        entry: Some("ui/summary.view.json".into()),
        ..WidgetDecl::default()
    };

    // Even when passed Ring1a, legacy [[widgets]] never produce imp.module@1 or writes.
    let adapted = adapt_legacy_widgets("my-notes", &[mod_w.clone(), spec_w.clone()], TrustRing::Ring1a)
        .expect("legacy widgets should adapt cleanly");
    assert_eq!(adapted.len(), 2);
    assert_eq!(adapted[0].kind, "my_notes.my-notes-panel");
    assert_eq!(adapted[0].representations[0].paradigm, PARADIGM_FRAME_V1);
    assert_eq!(adapted[0].representations[0].offline, OfflineMode::OnlineOnly);
    assert_eq!(adapted[0].capabilities.capabilities, vec!["ui.read", "state.read:notes"]);
    assert_eq!(adapted[0].capabilities.reads, Some(vec!["notes".into()]));
    assert_eq!(adapted[0].capabilities.writes, None);

    assert_eq!(adapted[1].kind, "my_notes.summary");
    assert_eq!(adapted[1].title, "summary");
    assert_eq!(adapted[1].representations[0].paradigm, PARADIGM_VIEW_V1);
    assert_eq!(adapted[1].representations[0].spec_ref.as_deref(), Some("ui/summary.view.json"));

    // Ring 3b strips the adapted imp.frame@1 offer while keeping imp.view@1 and tainting both.
    let r3b = adapt_legacy_widgets("my-notes", &[mod_w.clone(), spec_w], TrustRing::Ring3b).unwrap();
    assert!(r3b[0].representations.is_empty());
    assert_eq!(r3b[0].capabilities.tainted, Some(true));
    assert_eq!(r3b[1].representations[0].paradigm, PARADIGM_VIEW_V1);
    assert_eq!(r3b[1].capabilities.tainted, Some(true));

    // Rejects duplicates, raw URLs, traversal entries, and wildcard tables.
    assert!(has_code(
        &adapt_legacy_widgets("my-notes", &[mod_w.clone(), mod_w], TrustRing::Ring2).unwrap_err(),
        "duplicate_kind"
    ));
    let url_w = WidgetDecl {
        kind: "ext".into(),
        url: Some("https://example.com/w.html".into()),
        ..WidgetDecl::default()
    };
    assert_eq!(
        adapt_legacy_widget("my-notes", &url_w).unwrap_err().code,
        "unsupported_legacy_widget_url"
    );
    let trav_w = WidgetDecl {
        kind: "bad".into(),
        mode: Some(WidgetMode::Iframe),
        entry: Some("../escape.html".into()),
        ..WidgetDecl::default()
    };
    assert_eq!(adapt_legacy_widget("my-notes", &trav_w).unwrap_err().code, "invalid_entry");
    let wild_w = WidgetDecl {
        kind: "wild".into(),
        mode: Some(WidgetMode::Spec),
        tables: vec!["*".into()],
        ..WidgetDecl::default()
    };
    assert_eq!(adapt_legacy_widget("my-notes", &wild_w).unwrap_err().code, "capability_denied");
}

#[test]
fn all_six_first_party_ui_manifests_parse_cleanly_and_preserve_sibling_tables() {
    let root = repo_root();
    let expected: &[(&str, &[&str])] = &[
        (
            "workbench",
            &[
                "workbench.topbar",
                "workbench.rail",
                "workbench.bottombar",
                "workbench.omnibox",
                "workbench.feedback",
                "workbench.settings",
                "workbench.drafts",
            ],
        ),
        ("flywheel", &["flywheel.dashboard"]),
        ("models", &["models.quota_pill", "models.quota", "models.quota_detail"]),
        ("speech2text", &["speech2text.mic"]),
        ("tasks", &["tasks.board", "tasks.detail"]),
        (
            "swarm",
            &[
                "swarm.feed",
                "swarm.thread",
                "swarm.agents_pet",
                "swarm.agents",
                "swarm.agent_detail",
                "swarm.brief",
                "swarm.brief_detail",
            ],
        ),
    ];

    let mut all_kinds = BTreeSet::new();
    for (plugin, want_kinds) in expected {
        let pdir = root.join("packages").join(plugin);
        let raw = std::fs::read_to_string(pdir.join("plugin.toml"))
            .unwrap_or_else(|e| panic!("read {plugin}/plugin.toml: {e}"));
        let (spec, _) = parse_plugin_manifest_str(plugin, &pdir, &raw, None)
            .unwrap_or_else(|e| panic!("core parse {plugin}/plugin.toml: {e}"));
        assert_eq!(spec.name, *plugin);
        assert!(spec.widgets.is_empty(), "{plugin} must not use legacy [[widgets]]");

        let blocks = parse_ui_blocks_toml(plugin, &raw, TrustRing::Ring1a)
            .unwrap_or_else(|e| panic!("blocks parse {plugin}/plugin.toml: {e:?}"));
        let got: Vec<&str> = blocks.iter().map(|b| b.kind.as_str()).collect();
        assert_eq!(got, *want_kinds, "{plugin} block kinds mismatch");

        for b in &blocks {
            assert!(all_kinds.insert(b.kind.clone()), "duplicate kind {}", b.kind);
            let rep = &b.representations[0];
            assert_eq!(rep.paradigm, PARADIGM_MODULE_V1);
            assert!(rep.entry.is_some(), "{} missing entry", b.kind);
            if b.kind == "flywheel.dashboard" {
                assert_eq!(b.representations.len(), 2);
                assert_eq!(rep.offline, OfflineMode::Interactive);
                let glance = &b.representations[1];
                assert_eq!(glance.paradigm, PARADIGM_VIEW_V1);
                assert_eq!(glance.display_modes, vec![DisplayMode::Inline, DisplayMode::Glance]);
                assert_eq!(glance.size_slots, vec![SizeSlot::Sm, SizeSlot::Md]);
                assert_eq!(glance.offline, OfflineMode::Snapshot);
                assert_eq!(glance.optional_features, vec!["redact_locked".to_string()]);
                assert_eq!(glance.spec_ref.as_deref(), Some("ui/glance.view.json"));
            } else {
                assert_eq!(b.representations.len(), 1);
            }
            if matches!(b.kind.as_str(), "swarm.agents_pet" | "models.quota_pill") {
                assert!(
                    rep.display_modes.contains(&DisplayMode::Chrome),
                    "{} must declare chrome display mode",
                    b.kind
                );
            }
        }

        let filtered = filter_blocks_stage_a(&blocks, &StageAFilter::for_ring(TrustRing::Ring1a));
        assert_eq!(filtered, blocks);
    }

    // `packages/fs/plugin.toml` preserves [[ui.attachment_sources]] with zero [[ui.blocks]].
    let fs_raw = std::fs::read_to_string(root.join("packages/fs/plugin.toml")).unwrap();
    let fs_doc: toml::Value = toml::from_str(&fs_raw).unwrap();
    assert!(fs_doc["ui"]["attachment_sources"].as_array().is_some_and(|a| !a.is_empty()));
    assert!(parse_ui_blocks_toml("fs", &fs_raw, TrustRing::Ring1a).unwrap().is_empty());
}
