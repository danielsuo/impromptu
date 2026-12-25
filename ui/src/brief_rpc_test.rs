use super::*;
use crate::brief_rpc::sources::{validate_brief_note, wait_sig_for_test};
use impromptu_store::Node;
use impromptu_swarm::BRIEF_NOTE_NODE_KIND;
use impromptu_tasks::query::RecentTaskEventHints;

fn apply_ok(
    st: &mut BriefState,
    r: &BriefActionReq,
    now_ms: i64,
    head_seq: u64,
) -> (bool, Option<Value>) {
    apply_brief_action(st, r, now_ms, head_seq)
        .unwrap_or_else(|e| panic!("unexpected error {}: {}", e.0, e.1))
}

fn req(action: BriefActionKind) -> BriefActionReq {
    BriefActionReq {
        action,
        item_id: None,
        revision: None,
        until_ms: None,
        at_ms: None,
        at_seq: None,
        expected_version: None,
    }
}

fn make_decide(id: &str, kind: DecideKind, priority: u8, blocks: usize, since_ms: i64) -> DecideItem {
    DecideItem {
        id: id.into(),
        revision: "r1:0".into(),
        kind,
        source: "tasks",
        priority,
        blocks_count: blocks,
        since_ms,
        age_ms: 1_000_000 - since_ms,
        title: id.into(),
        summary: String::new(),
        options: Vec::new(),
        default_option: None,
        route: "/?view=tasks".into(),
        links: BriefLinks::default(),
        reply_target: None,
        actions: Vec::new(),
        detail: Value::Null,
    }
}

fn make_note(id: &str, tags: &[&str], body: Value) -> Node {
    Node {
        id: id.into(),
        tags: tags.iter().map(|t| (*t).to_string()).collect(),
        owner: "agent:cos".into(),
        body,
        version: 1,
        updated_at: 10_000,
        deleted: false,
    }
}

fn viewer_for(principal: &str) -> BriefViewer {
    let caller = Caller::from_external(principal).expect("caller");
    let mut handles = BTreeSet::new();
    if let Some(id) = principal.strip_prefix("human:") {
        handles.insert(id.to_string());
    }
    BriefViewer {
        is_human: caller.is_human(),
        caller,
        principal: principal.to_string(),
        handles,
    }
}

#[test]
fn state_transitions_watermark_snooze_boundary_and_dismiss_fencing() {
    let mut st = BriefState::empty("default", "human:alice");
    let wm0 = st.watermark_view(100_000_000);
    assert!(wm0.first_visit);
    assert_eq!(wm0.since_ms, 100_000_000 - DEFAULT_WINDOW_MS);
    assert!(!wm0.can_undo);

    // Undo without history is 409.
    assert_eq!(
        apply_brief_action(&mut st, &req(BriefActionKind::UndoCaughtUp), 1_000, 10)
            .unwrap_err()
            .0,
        StatusCode::CONFLICT
    );

    // Future at_ms / at_seq rejected.
    let mut bad = req(BriefActionKind::MarkCaughtUp);
    bad.at_ms = Some(2_000);
    assert_eq!(apply_brief_action(&mut st, &bad, 1_000, 10).unwrap_err().0, StatusCode::BAD_REQUEST);
    let mut bad_seq = req(BriefActionKind::MarkCaughtUp);
    bad_seq.at_seq = Some(11);
    assert_eq!(
        apply_brief_action(&mut st, &bad_seq, 1_000, 10).unwrap_err().0,
        StatusCode::BAD_REQUEST
    );

    // First mark, exact no-op mark preserves prior_watermark, second mark + undo restores exact.
    let (ch, undo) = apply_ok(&mut st, &req(BriefActionKind::MarkCaughtUp), 1_000, 10);
    assert!(ch && undo.is_some());
    let (ch_noop, _) = apply_ok(&mut st, &req(BriefActionKind::MarkCaughtUp), 1_000, 10);
    assert!(!ch_noop);
    assert_eq!(
        st.prior_watermark,
        Some(PriorWatermark { caught_up_at_ms: None, caught_up_seq: None })
    );
    apply_ok(&mut st, &req(BriefActionKind::MarkCaughtUp), 2_500, 25);
    apply_ok(&mut st, &req(BriefActionKind::UndoCaughtUp), 3_000, 30);
    assert_eq!((st.caught_up_at_ms, st.caught_up_seq), (Some(1_000), Some(10)));
    assert!(st.prior_watermark.is_none());

    // Snooze hides strictly while now_ms < until_ms and reappears at now_ms == until_ms.
    let mut sn = req(BriefActionKind::Snooze);
    sn.item_id = Some("decision:task:t1".into());
    sn.until_ms = Some(5_000);
    assert_eq!(apply_brief_action(&mut st, &sn, 5_000, 30).unwrap_err().0, StatusCode::BAD_REQUEST);
    apply_ok(&mut st, &sn, 3_000, 30);
    assert_eq!(
        evaluate_overlay(&st, "decision:task:t1", "r1:a", 4_999),
        OverlayVerdict::Snoozed(5_000)
    );
    assert_eq!(evaluate_overlay(&st, "decision:task:t1", "r1:a", 5_000), OverlayVerdict::Visible);
    assert_eq!(st.next_snooze_expiry_ms(4_999), Some(5_000));
    assert_eq!(st.next_snooze_expiry_ms(5_000), None);

    // Unsnooze removes active snooze.
    let mut unsn = req(BriefActionKind::Unsnooze);
    unsn.item_id = Some("decision:task:t1".into());
    assert!(apply_ok(&mut st, &unsn, 4_000, 30).0);
    assert_eq!(evaluate_overlay(&st, "decision:task:t1", "r1:a", 4_000), OverlayVerdict::Visible);

    // Revision-fenced dismiss + conflicting undismiss 409 + exact undismiss.
    let mut dm = req(BriefActionKind::Dismiss);
    dm.item_id = Some("blocked:suite:arch".into());
    dm.revision = Some("r1:one".into());
    apply_ok(&mut st, &dm, 4_000, 30);
    assert_eq!(
        evaluate_overlay(&st, "blocked:suite:arch", "r1:one", 4_000),
        OverlayVerdict::Dismissed
    );
    assert_eq!(
        evaluate_overlay(&st, "blocked:suite:arch", "r1:two", 4_000),
        OverlayVerdict::Visible
    );
    let mut undm = req(BriefActionKind::Undismiss);
    undm.item_id = Some("blocked:suite:arch".into());
    undm.revision = Some("r1:stale".into());
    assert_eq!(apply_brief_action(&mut st, &undm, 4_000, 30).unwrap_err().0, StatusCode::CONFLICT);
    undm.revision = Some("r1:one".into());
    assert!(apply_ok(&mut st, &undm, 4_000, 30).0);
    assert_eq!(
        evaluate_overlay(&st, "blocked:suite:arch", "r1:one", 4_000),
        OverlayVerdict::Visible
    );
}

#[test]
fn state_node_ids_and_viewer_matching_are_strictly_isolated() {
    let a1 = brief_state_node_id("human:alice", "default", "human:alice").unwrap();
    let a2 = brief_state_node_id("human:alice", "secondary", "human:alice").unwrap();
    let b1 = brief_state_node_id("human:bob", "default", "human:bob").unwrap();
    let p1 = brief_state_node_id("human:owner", "default", "human:alice").unwrap();
    assert_ne!(a1, a2);
    assert_ne!(a1, b1);
    assert_ne!(a1, p1);
    assert!(a1.starts_with("state:human:alice:swarm.brief."));

    let alice = viewer_for("human:alice");
    assert!(alice.matches_wait_kind(WaitTargetKind::Human, "alice"));
    assert!(alice.matches_wait_kind(WaitTargetKind::Role, "human"));
    assert!(!alice.matches_wait_kind(WaitTargetKind::Human, "bob"));
    assert!(!alice.matches_wait_kind(WaitTargetKind::Human, "owner"));
    assert!(!alice.matches_wait_kind(WaitTargetKind::Role, "reviewer"));
    assert!(!alice.matches_wait_kind(WaitTargetKind::Agent, "worker-1"));
    assert!(!alice.matches_wait_kind(WaitTargetKind::External, "ci"));

    let agent = viewer_for("agent:worker-1");
    assert!(!agent.matches_wait_kind(WaitTargetKind::Role, "human"));
    assert!(!agent.matches_wait_kind(WaitTargetKind::Human, "owner"));
}

#[test]
fn rank_decide_orders_by_priority_kind_blocks_age_and_id() {
    let mut items = vec![
        make_decide("triage-p1", DecideKind::Triage, 1, 0, 10),
        make_decide("dec-p1-new", DecideKind::Decision, 1, 0, 500),
        make_decide("dec-p1-old", DecideKind::Decision, 1, 0, 100),
        make_decide("dec-p1-blocks", DecideKind::Decision, 1, 3, 900),
        make_decide("app-p1", DecideKind::Approval, 1, 0, 999),
        make_decide("blk-p1", DecideKind::Blocked, 1, 0, 50),
        make_decide("rev-p1", DecideKind::Review, 1, 0, 20),
        make_decide("triage-p0", DecideKind::Triage, 0, 0, 999),
    ];
    rank_decide_items(&mut items);
    let got: Vec<&str> = items.iter().map(|i| i.id.as_str()).collect();
    assert_eq!(
        got,
        vec![
            "triage-p0",
            "app-p1",
            "dec-p1-blocks",
            "dec-p1-old",
            "dec-p1-new",
            "blk-p1",
            "rev-p1",
            "triage-p1",
        ]
    );
}

#[test]
fn brief_note_validation_fences_watermark_expiry_scope_and_taint() {
    let alice = viewer_for("human:alice");
    let wm = WatermarkView {
        first_visit: false,
        caught_up_at_ms: Some(1_000),
        caught_up_seq: Some(10),
        since_ms: 1_000,
        since_seq: Some(10),
        can_undo: false,
        prior_caught_up_at_ms: None,
        prior_caught_up_seq: None,
    };
    let ok = make_note(
        "bn-ok",
        &[BRIEF_NOTE_NODE_KIND],
        json!({
            "schema_version": 1,
            "summary": "All calm.",
            "highlights": ["One fix landed"],
            "as_of_ms": 2_000,
            "as_of_seq": 15,
            "since_ms": 1_000,
            "since_seq": 10,
            "expires_at_ms": 5_000,
            "principal": "human:alice",
            "store_id": "default"
        }),
    );
    let (specific, narr, exp) =
        validate_brief_note(&ok, "default", &alice, &wm, 20, 3_000).expect("valid");
    assert!(specific);
    assert_eq!(narr.summary, "All calm.");
    assert_eq!(exp, Some(5_000));

    // Immutable node.owner wins over spoofed body.author; body.author is only a fallback.
    let mut spoof_body = ok.body.clone();
    spoof_body["author"] = json!("human:owner");
    let spoof = make_note("bn-spoof", &[BRIEF_NOTE_NODE_KIND], spoof_body);
    let (_, spoof_narr, _) =
        validate_brief_note(&spoof, "default", &alice, &wm, 20, 3_000).expect("valid");
    assert_eq!(spoof_narr.author, "agent:cos");

    // Expired at exact boundary, wrong store, wrong principal, tainted, bad schema, stale seq.
    assert!(validate_brief_note(&ok, "default", &alice, &wm, 20, 5_000).is_none());
    assert!(validate_brief_note(&ok, "other", &alice, &wm, 20, 3_000).is_none());
    assert!(validate_brief_note(&ok, "default", &viewer_for("human:bob"), &wm, 20, 3_000).is_none());
    let tainted = make_note("bn-t", &[BRIEF_NOTE_NODE_KIND, "tainted"], ok.body.clone());
    assert!(validate_brief_note(&tainted, "default", &alice, &wm, 20, 3_000).is_none());
    for bad_body in [
        json!({ "schema_version": 2, "summary": "x", "as_of_ms": 2_000 }),
        json!({ "summary": "x", "as_of_ms": 1_000 }),
        json!({ "summary": "x", "as_of_ms": 2_000, "as_of_seq": 10 }),
        json!({ "summary": "x", "as_of_ms": 2_000, "as_of_seq": 21 }),
        json!({ "summary": "x", "as_of_ms": 2_000, "since_seq": 9 }),
        json!({ "summary": "x", "as_of_ms": 2_000, "highlights": [123] }),
        json!({ "summary": "   ", "as_of_ms": 2_000 }),
        json!({ "summary": "x", "as_of_ms": 2_000, "store_id": 42 }),
        json!({ "summary": "x", "as_of_ms": 2_000, "store_id": "  " }),
        json!({ "summary": "x", "as_of_ms": 2_000, "principal": ["human:alice"] }),
        json!({ "summary": "x", "as_of_ms": 2_000, "principal": "" }),
    ] {
        let n = make_note("bn-bad", &[BRIEF_NOTE_NODE_KIND], bad_body.clone());
        assert!(
            validate_brief_note(&n, "default", &alice, &wm, 20, 3_000).is_none(),
            "should reject {bad_body}"
        );
    }
}

#[test]
fn wait_sig_ignores_volatile_event_hints_and_tracks_since_ms() {
    let alice = viewer_for("human:alice");
    let wt = WaitTarget::parse("human:alice").expect("wait target");
    let waits_r1 = vec![WaitTargetView::from_target(wt.clone(), Some(1_000))];
    let mut hints = RecentTaskEventHints::default();
    hints
        .wait_reason
        .insert(("t-1".into(), "human:alice".into()), (1_000, "thread_ask".into()));
    let with_hint = wait_sig_for_test("t-1", &waits_r1, &alice, &hints);
    let evicted = wait_sig_for_test("t-1", &waits_r1, &alice, &RecentTaskEventHints::default());
    assert_eq!(with_hint, evicted);

    let waits_r2 = vec![WaitTargetView::from_target(wt, Some(2_000))];
    let reopened = wait_sig_for_test("t-1", &waits_r2, &alice, &RecentTaskEventHints::default());
    assert_ne!(evicted, reopened);
}

#[test]
fn brief_etag_ignores_volatile_clock_and_seq_fields() {
    let key = BriefCacheKey {
        store_path: PathBuf::from("/tmp/store.db"),
        store_id: "default".into(),
        viewer_principal: "human:alice".into(),
        viewer_scope: "scope-a".into(),
        summary_only: false,
    };
    let meta = StoreSyncMeta {
        store_uid: "uid-1".into(),
        schema_version: 1,
        head_seq: 10,
        ..Default::default()
    };
    let st = BriefState::empty("default", "human:alice");
    let mut r1 = BriefResponse {
        ok: true,
        schema_version: BRIEF_SCHEMA_VERSION,
        store_id: "default".into(),
        viewer_principal: "human:alice".into(),
        now_ms: 1_000_000,
        head_seq: 10,
        state_version: 0,
        watermark: st.watermark_view(1_000_000),
        plugins: BriefPlugins {
            swarm: true,
            tasks: true,
            flywheel: true,
            models: true,
            diff: true,
            views: true,
        },
        decide_count: 1,
        decide_truncated: false,
        snoozed_count: 0,
        dismissed_count: 0,
        next_expiry_ms: None,
        decide: Some(vec![make_decide("d-1", DecideKind::Decision, 1, 0, 500)]),
        know: None,
        in_motion: None,
    };
    let etag_ok = |r: &BriefResponse| {
        build_brief_etag(&key, &meta, r)
            .unwrap_or_else(|e| panic!("unexpected etag error {}: {}", e.0, e.1))
    };
    let e1 = etag_ok(&r1);
    r1.now_ms = 1_060_000;
    r1.head_seq = 99;
    r1.watermark = st.watermark_view(1_060_000);
    r1.decide.as_mut().unwrap()[0].age_ms = 1_059_500;
    let e2 = etag_ok(&r1);
    assert_eq!(e1, e2);

    r1.decide.as_mut().unwrap()[0].revision = "r1:changed".into();
    let e3 = etag_ok(&r1);
    assert_ne!(e2, e3);
}
