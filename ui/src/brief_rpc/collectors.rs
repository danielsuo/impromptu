//! Peer-plugin (`flywheel`, `views`, `diff`, `models`), `know` delta, `brief_note`
//! narrative, and `in_motion` collectors for [`super::project_brief`].

use super::*;

struct LaneStop<'a> {
    id: &'a str,
    source: &'static str,
    rev_parts: &'a [&'a str],
    since_ms: i64,
    title: String,
    summary: String,
    primary: BriefAction,
    detail: Value,
}

pub(super) fn collect_lane_stops(
    lane: &LaneStateSummary,
    plugins: BriefPlugins,
    now_ms: i64,
    out: &mut Vec<DecideItem>,
) {
    let ctrl_path = if plugins.flywheel { FLYWHEEL_CONTROL_PATH } else { TASKS_PIPELINE_CONTROL_PATH };
    let route = if plugins.tasks { "/?view=tasks&tab=pipeline" } else { "/?view=flywheel" };
    let disp_src = if plugins.flywheel { "flywheel" } else { "tasks" };
    let mut push_lane = |stop: LaneStop<'_>| {
        let revision = compute_revision(stop.rev_parts);
        let mut actions = vec![stop.primary];
        append_overlay_actions(&mut actions, stop.id, &revision, true);
        out.push(DecideItem {
            id: stop.id.to_string(),
            revision,
            kind: DecideKind::Blocked,
            source: stop.source,
            priority: 0,
            blocks_count: 0,
            since_ms: stop.since_ms,
            age_ms: now_ms.saturating_sub(stop.since_ms).max(0),
            title: stop.title,
            summary: snippet_line(&stop.summary, 200),
            options: Vec::new(),
            default_option: None,
            route: route.to_string(),
            links: BriefLinks::default(),
            reply_target: None,
            actions,
            detail: stop.detail,
        });
    };

    let pv = lane.pause_version.to_string();
    let disp_reason = lane.dispatch.circuit_reason.as_deref().unwrap_or("");
    let disp_since = lane.dispatch.circuit_opened_at_ms.unwrap_or(now_ms);
    let disp_opened_s = lane.dispatch.circuit_opened_at_ms.unwrap_or(0).to_string();
    let disp_reset_s = lane.dispatch.last_reset_at_ms.unwrap_or(0).to_string();
    if lane.dispatch.has_open_canary_breaker() {
        let summary = if disp_reason.is_empty() {
            "New task dispatch halted by circuit breaker".to_string()
        } else {
            disp_reason.to_string()
        };
        let mut btn = action_btn(
            "reset_breaker",
            "Reset breaker",
            DoorClass::OneWay,
            "POST",
            ctrl_path,
            Some(json!({ "action": "reset_breaker" })),
            true,
        );
        btn.confirm = Some(BriefConfirm {
            title: "Reset dispatch circuit breaker?".into(),
            message: snippet_line(&summary, 200),
            confirm_label: "Reset breaker".into(),
        });
        push_lane(LaneStop {
            id: "blocked:lane:dispatch:breaker",
            source: disp_src,
            rev_parts: &["lane:breaker", &pv, &disp_opened_s, &disp_reset_s, disp_reason],
            since_ms: disp_since,
            title: "Circuit breaker open — dispatch halted".into(),
            summary,
            primary: btn,
            detail: json!({ "lane": "dispatch", "reason": lane.dispatch.circuit_reason }),
        });
    } else if lane.dispatch.is_externally_paused() {
        let summary = if disp_reason.is_empty() {
            "Task dispatch paused by operator".to_string()
        } else {
            disp_reason.to_string()
        };
        push_lane(LaneStop {
            id: "blocked:lane:dispatch:pause",
            source: disp_src,
            rev_parts: &["lane:pause", &pv, &disp_opened_s, &disp_reset_s, disp_reason],
            since_ms: disp_since,
            title: "Task dispatch paused".into(),
            summary,
            primary: action_btn(
                "resume_dispatch",
                "Resume",
                DoorClass::TwoWay,
                "POST",
                ctrl_path,
                Some(json!({ "action": "resume_dispatch" })),
                true,
            ),
            detail: json!({ "lane": "dispatch", "paused": true, "reason": lane.dispatch.circuit_reason }),
        });
    }

    if !plugins.flywheel {
        return;
    }
    let train_btn = |lane_name: &str, paused: bool, retry_label: &str| {
        let (act, label) =
            if paused { ("resume_train", "Resume") } else { ("kick_train", retry_label) };
        action_btn(
            act,
            label,
            DoorClass::TwoWay,
            "POST",
            FLYWHEEL_CONTROL_PATH,
            Some(json!({ "action": act, "lane": lane_name })),
            true,
        )
    };
    let th = &lane.train_health;
    let prom_paused_s = if th.promote_paused { "1" } else { "0" };
    let prom_paused_at_s = lane.promote_paused_at_ms.unwrap_or(0).to_string();
    let prom_since = th.promote_updated_at_ms.unwrap_or(now_ms);
    if let Some(culprit) = th.blocked_culprit_rev {
        let cs = culprit.to_string();
        let err = th.promote_last_error.as_deref().unwrap_or("Promote rollout blocked");
        push_lane(LaneStop {
            id: "blocked:lane:promote",
            source: "flywheel",
            rev_parts: &["lane:promote", &cs, err, prom_paused_s, &prom_paused_at_s],
            since_ms: prom_since,
            title: format!("Promote lane halted on culprit @{culprit}"),
            summary: err.to_string(),
            primary: train_btn("promote", th.promote_paused, "Retry promote"),
            detail: json!({
                "lane": "promote", "blocked_culprit_rev": culprit,
                "paused": th.promote_paused, "last_error": th.promote_last_error,
            }),
        });
    } else if th.promote_paused {
        let reason = th.promote_pause_reason.as_deref().unwrap_or("Promote lane paused");
        let by = th.promote_paused_by.as_deref().unwrap_or("");
        push_lane(LaneStop {
            id: "blocked:lane:promote",
            source: "flywheel",
            rev_parts: &["lane:promote:paused", &prom_paused_at_s, by, reason],
            since_ms: lane.promote_paused_at_ms.unwrap_or(prom_since),
            title: "Promote lane paused".into(),
            summary: reason.to_string(),
            primary: train_btn("promote", true, "Retry promote"),
            detail: json!({ "lane": "promote", "paused": true, "reason": th.promote_pause_reason }),
        });
    }

    let merge_paused_s = if th.merge_paused { "1" } else { "0" };
    let merge_paused_at_s = lane.merge_paused_at_ms.unwrap_or(0).to_string();
    let merge_since = th.merge_last_error_at_ms.unwrap_or(now_ms);
    if let Some(ref br) = th.baseline_red {
        let br_ts = pos_i64(br, "detected_at_ms").or_else(|| pos_i64(br, "since_ms"));
        let br_ts_s = br_ts.unwrap_or(0).to_string();
        let since = br_ts.unwrap_or(merge_since);
        let detail = non_empty_str(br, "reason")
            .or_else(|| non_empty_str(br, "summary"))
            .or(th.merge_last_error.as_deref())
            .unwrap_or("Baseline verification red");
        push_lane(LaneStop {
            id: "blocked:lane:submit",
            source: "flywheel",
            rev_parts: &["lane:submit:red", &br_ts_s, detail, merge_paused_s, &merge_paused_at_s],
            since_ms: since,
            title: "Submit lane halted — baseline red".into(),
            summary: detail.to_string(),
            primary: train_btn("submit", th.merge_paused, "Retry submit"),
            detail: json!({ "lane": "submit", "paused": th.merge_paused, "baseline_red": br }),
        });
    } else if th.merge_consecutive_errors >= MERGE_TRAIN_ERROR_THRESHOLD {
        let errs = th.merge_consecutive_errors.to_string();
        let err_at_s = th.merge_last_error_at_ms.unwrap_or(0).to_string();
        let detail = th.merge_last_error.as_deref().unwrap_or("Submit train error cap reached");
        push_lane(LaneStop {
            id: "blocked:lane:submit",
            source: "flywheel",
            rev_parts: &[
                "lane:submit:err",
                &errs,
                &err_at_s,
                detail,
                merge_paused_s,
                &merge_paused_at_s,
            ],
            since_ms: merge_since,
            title: format!("Submit lane halted after {} consecutive errors", th.merge_consecutive_errors),
            summary: detail.to_string(),
            primary: train_btn("submit", th.merge_paused, "Retry submit"),
            detail: json!({
                "lane": "submit", "paused": th.merge_paused,
                "consecutive_errors": th.merge_consecutive_errors,
                "last_error": th.merge_last_error,
            }),
        });
    } else if th.merge_paused {
        let reason = th.merge_pause_reason.as_deref().unwrap_or("Submit lane paused");
        let by = th.merge_paused_by.as_deref().unwrap_or("");
        push_lane(LaneStop {
            id: "blocked:lane:submit",
            source: "flywheel",
            rev_parts: &["lane:submit:paused", &merge_paused_at_s, by, reason],
            since_ms: lane.merge_paused_at_ms.unwrap_or(merge_since),
            title: "Submit lane paused".into(),
            summary: reason.to_string(),
            primary: train_btn("submit", true, "Retry submit"),
            detail: json!({ "lane": "submit", "paused": true, "reason": th.merge_pause_reason }),
        });
    }
}

pub(super) fn collect_flywheel_triage_and_health(
    inp: &BriefProjectInput<'_>,
    wm: &WatermarkView,
    decide: &mut Vec<DecideItem>,
    heads_up: &mut Vec<HeadsUpItem>,
    next_expiry_ms: &mut Option<i64>,
    cacheable: &mut bool,
) -> Option<BriefHealthSummary> {
    if inp.viewer.is_human {
        match read_pending_triage_items(
            inp.store,
            PendingTriageReadOpts {
                binding_tag: BINDING_TAG,
                limit: MAX_TRIAGE_ITEMS,
                now_ms: inp.now_ms,
            },
            |_| {},
            |id| format!("/api/flywheel/triage/{}", percent_encode_component(id)),
            sanitize_triage_https_url,
        ) {
            Ok((items, exp)) => {
                record_future_expiry(next_expiry_ms, exp, inp.now_ms);
                let (routing, has_external, binding_nodes, fetch_failed) =
                    if inp.summary_only || items.is_empty() {
                        (None, false, BTreeMap::new(), false)
                    } else {
                        let routing = match load_flywheel_routing_for_server(inp.cfg) {
                            Ok(r) => Some(r),
                            Err(err) => {
                                eprintln!("[ui/brief] flywheel routing load failed (failing closed to one_way): {err}");
                                *cacheable = false;
                                None
                            }
                        };
                        let has_ext = routing.as_ref().is_some_and(|(execs, _)| {
                            execs.iter().any(|e| e.kind.eq_ignore_ascii_case("external"))
                        });
                        let fetch_ids: Vec<String> = items
                            .iter()
                            .filter(|it| {
                                has_ext
                                    || it
                                        .expected_revision
                                        .as_deref()
                                        .map(str::trim)
                                        .is_none_or(str::is_empty)
                            })
                            .map(|it| it.id.clone())
                            .collect();
                        let (nodes, failed) = if fetch_ids.is_empty() {
                            (BTreeMap::new(), false)
                        } else {
                            match snapshot_nodes_map(inp.store, &fetch_ids) {
                                Ok(m) => (m, false),
                                Err(_) => {
                                    *cacheable = false;
                                    (BTreeMap::new(), true)
                                }
                            }
                        };
                        (routing, has_ext, nodes, failed)
                    };
                for it in items {
                    let id = format!("triage:binding:{}", it.id);
                    let upd_s = it.updated_at.to_string();
                    let exp_rev_opt =
                        it.expected_revision.as_deref().map(str::trim).filter(|s| !s.is_empty());
                    let revision =
                        compute_revision(&["triage", &it.id, exp_rev_opt.unwrap_or(""), &upd_s]);
                    let route = format!(
                        "/?view=flywheel&tab=triage&focus={}",
                        percent_encode_component(&it.id)
                    );
                    let mut actions = Vec::new();
                    if !inp.summary_only {
                        let path = it.action_path.clone().unwrap_or_else(|| {
                            format!("/api/flywheel/triage/{}", percent_encode_component(&it.id))
                        });
                        let bnode = binding_nodes.get(&it.id).filter(|n| !n.deleted);
                        let is_one_way = |act: &str| match routing.as_ref() {
                            None => true,
                            Some((execs, srcs)) if has_external => {
                                if fetch_failed || bnode.is_none() {
                                    true
                                } else {
                                    triage_action_requires_one_way(
                                        execs,
                                        srcs,
                                        act,
                                        bnode.map(|n| &n.body),
                                        None,
                                    )
                                }
                            }
                            Some(_) => false,
                        };
                        if has_external && bnode.is_none() {
                            *cacheable = false;
                        }
                        let short_title = snippet_line(&it.title, 80);
                        let routing_unknown = routing.is_none() || (has_external && (fetch_failed || bnode.is_none()));
                        if let Some(rev) = exp_rev_opt {
                            let one_way = is_one_way("accept");
                            let mut btn = action_btn(
                                "accept",
                                "Accept",
                                if one_way { DoorClass::OneWay } else { DoorClass::TwoWay },
                                "POST",
                                path.clone(),
                                Some(json!({ "action": "accept", "expected_revision": rev })),
                                true,
                            );
                            if one_way {
                                let message = if routing_unknown {
                                    "Executor routing could not be verified; confirm before dispatching."
                                } else {
                                    "Dispatches this item to an external executor and cannot be undone automatically."
                                };
                                btn.confirm = Some(BriefConfirm {
                                    title: format!("Accept '{short_title}'?"),
                                    message: message.into(),
                                    confirm_label: "Accept".into(),
                                });
                            }
                            actions.push(btn);
                        }
                        let reject_body = if let Some(rev) = exp_rev_opt {
                            Some(json!({ "action": "reject", "expected_revision": rev }))
                        } else {
                            bnode.map(|n| json!({ "action": "reject", "expected_version": n.version }))
                        };
                        if let Some(body) = reject_body {
                            let one_way = is_one_way("reject");
                            let mut btn = action_btn(
                                "reject",
                                "Reject",
                                if one_way { DoorClass::OneWay } else { DoorClass::TwoWay },
                                "POST",
                                path,
                                Some(body),
                                false,
                            );
                            if one_way {
                                let message = if routing_unknown {
                                    "Executor routing could not be verified; confirm before rejecting."
                                } else {
                                    "Cancels an active external execution and cannot be undone automatically."
                                };
                                btn.confirm = Some(BriefConfirm {
                                    title: format!("Reject '{short_title}'?"),
                                    message: message.into(),
                                    confirm_label: "Reject".into(),
                                });
                            }
                            actions.push(btn);
                        }
                        if actions.is_empty() {
                            actions.push(action_btn(
                                "open",
                                "Open",
                                DoorClass::Read,
                                "GET",
                                route.clone(),
                                None,
                                true,
                            ));
                        }
                        append_overlay_actions(&mut actions, &id, &revision, true);
                    }
                    let since_ms = if it.updated_at > 0 { it.updated_at } else { inp.now_ms };
                    decide.push(DecideItem {
                        id,
                        revision,
                        kind: DecideKind::Triage,
                        source: "flywheel",
                        priority: it.priority.min(4),
                        blocks_count: 0,
                        since_ms,
                        age_ms: inp.now_ms.saturating_sub(since_ms).max(0),
                        title: snippet_line(&it.title, 120),
                        summary: snippet_line(&it.ask, 200),
                        options: Vec::new(),
                        default_option: None,
                        route,
                        links: BriefLinks {
                            binding_id: Some(it.id.clone()),
                            ..BriefLinks::default()
                        },
                        reply_target: None,
                        actions,
                        detail: serde_json::to_value(&it).unwrap_or(Value::Null),
                    });
                }
            }
            Err(_) => *cacheable = false,
        }
    }

    let scorecard = match build_health_scorecard_json(
        inp.cfg.config_path.as_deref(),
        inp.store,
        inp.now_ms,
        false,
    ) {
        Ok(v) => v,
        Err(_) => {
            *cacheable = false;
            return None;
        }
    };
    let mut health_summary = None;
    if scorecard.get("enabled").and_then(Value::as_bool) == Some(true) {
        if let Some(suites) = scorecard.get("suites").and_then(Value::as_array) {
            let (mut total, mut passing, mut warning, mut failing, mut pending) = (0, 0, 0, 0, 0);
            for s in suites {
                if s.get("enabled").and_then(Value::as_bool) != Some(true) {
                    continue;
                }
                let Some(sid) = non_empty_str(s, "suite_id") else { continue };
                total += 1;
                let label = non_empty_str(s, "label").unwrap_or(sid);
                let gate = non_empty_str(s, "gate").unwrap_or("triage");
                let status = non_empty_str(s, "last_status")
                    .unwrap_or("pending")
                    .to_ascii_lowercase();
                let last_err = non_empty_str(s, "last_error").unwrap_or("");
                let last_rev = non_empty_str(s, "last_revision").unwrap_or("");
                let last_run = pos_i64(s, "last_run_at_ms");
                let open_v = s.get("open_violations_count").and_then(Value::as_u64).unwrap_or(0);
                let ratchet_failed = s.get("ratchet_ok").and_then(Value::as_bool) == Some(false);
                let is_run_err =
                    matches!(status.as_str(), "error" | "run_error" | "timeout" | "timed_out");
                let is_fail = matches!(status.as_str(), "fail" | "failed");
                let is_warn = matches!(status.as_str(), "warn" | "warning");
                let is_pass = matches!(status.as_str(), "pass" | "passed");
                let is_blocking = gate.eq_ignore_ascii_case("blocking");
                if is_run_err || is_fail {
                    failing += 1;
                } else if is_warn || ratchet_failed {
                    warning += 1;
                } else if is_pass {
                    passing += 1;
                } else {
                    pending += 1;
                }
                let run_s = last_run.unwrap_or(0).to_string();
                let ov_s = open_v.to_string();
                let rf_s = if ratchet_failed { "1" } else { "0" };
                let revision = compute_revision(&[
                    "suite", sid, &status, &run_s, last_err, last_rev, &ov_s, rf_s,
                ]);
                let route = format!(
                    "/?view=flywheel&tab=health&focus={}",
                    percent_encode_component(sid)
                );
                let at_ms = last_run.unwrap_or(inp.now_ms);
                if is_run_err || (is_blocking && is_fail) {
                    let id = format!("blocked:suite:{sid}");
                    let summary = if !last_err.is_empty() {
                        last_err.to_string()
                    } else if is_run_err {
                        format!("Health suite '{label}' ended with {status}")
                    } else {
                        format!("Blocking health gate '{label}' failed")
                    };
                    let mut actions = vec![action_btn(
                        "run",
                        "Run",
                        DoorClass::TwoWay,
                        "POST",
                        "/api/flywheel/health/run",
                        Some(json!({ "suite_id": sid, "force": true })),
                        true,
                    )];
                    append_overlay_actions(&mut actions, &id, &revision, true);
                    decide.push(DecideItem {
                        id,
                        revision,
                        kind: DecideKind::Blocked,
                        source: "flywheel",
                        priority: if is_blocking { 0 } else { 1 },
                        blocks_count: 0,
                        since_ms: at_ms,
                        age_ms: inp.now_ms.saturating_sub(at_ms).max(0),
                        title: snippet_line(&format!("{label} ({status})"), 120),
                        summary: snippet_line(&summary, 200),
                        options: Vec::new(),
                        default_option: None,
                        route,
                        links: BriefLinks {
                            suite_id: Some(sid.to_string()),
                            ..BriefLinks::default()
                        },
                        reply_target: None,
                        actions,
                        detail: json!({
                            "suite_id": sid, "label": label, "gate": gate,
                            "last_status": status, "last_run_at_ms": last_run,
                            "last_error": (!last_err.is_empty()).then_some(last_err),
                            "ratchet_ok": !ratchet_failed, "open_violations_count": open_v,
                        }),
                    });
                } else if !inp.summary_only && (is_fail || is_warn || ratchet_failed) {
                    let id = format!("heads_up:suite:{sid}");
                    let streak = s
                        .get("history")
                        .and_then(Value::as_array)
                        .map_or(0usize, |h| {
                            h.iter()
                                .rev()
                                .take_while(|pt| {
                                    pt.get("status").and_then(Value::as_str).is_some_and(|st| {
                                        matches!(
                                            st.to_ascii_lowercase().as_str(),
                                            "fail" | "failed" | "error" | "timeout"
                                        )
                                    })
                                })
                                .count()
                        });
                    let summary = if !last_err.is_empty() {
                        last_err.to_string()
                    } else if streak >= 2 {
                        format!("{label} failed {streak}x in a row")
                    } else if ratchet_failed {
                        format!("{label} ratchet check regressed")
                    } else {
                        format!("{label} reported {status} ({open_v} open)")
                    };
                    let mut actions = vec![action_btn(
                        "run",
                        "Run",
                        DoorClass::TwoWay,
                        "POST",
                        "/api/flywheel/health/run",
                        Some(json!({ "suite_id": sid, "force": true })),
                        true,
                    )];
                    append_overlay_actions(&mut actions, &id, &revision, false);
                    heads_up.push(HeadsUpItem {
                        id,
                        revision,
                        kind: "health_suite",
                        source: "flywheel",
                        severity: if is_fail || ratchet_failed { "danger" } else { "warn" },
                        title: snippet_line(&format!("{label}: {status}"), 120),
                        summary: snippet_line(&summary, 200),
                        at_ms,
                        route,
                        actions,
                        detail: json!({
                            "suite_id": sid, "gate": gate, "last_status": status,
                            "ratchet_ok": !ratchet_failed, "open_violations_count": open_v,
                            "failure_streak": streak,
                        }),
                    });
                }
            }
            if total > 0 {
                let status = if failing > 0 {
                    "failing"
                } else if warning > 0 {
                    "warning"
                } else if passing > 0 {
                    "healthy"
                } else {
                    "pending"
                };
                health_summary =
                    Some(BriefHealthSummary { status, total, passing, warning, failing, pending });
            }
        }
    }

    if !inp.summary_only {
        if let Ok(Some(node)) = inp.store.node_get(SHIFT_LEFT_STATE_NODE_ID) {
            if !node.deleted {
                if let Some(entries) = node.body.get("entries").and_then(Value::as_object) {
                    let mut incidents = Vec::new();
                    for (fp, ent) in entries {
                        let Some(occs) = ent.get("occurrences").and_then(Value::as_array) else {
                            continue;
                        };
                        if occs.len() < 2 {
                            continue;
                        }
                        let latest = occs
                            .iter()
                            .filter_map(|o| o.get("ts_ms").and_then(Value::as_i64))
                            .max()
                            .unwrap_or(0);
                        if latest <= wm.since_ms {
                            continue;
                        }
                        let cls = non_empty_str(ent, "defect_class").unwrap_or(fp);
                        let src_kind = non_empty_str(ent, "source_kind").unwrap_or("incident");
                        let id = format!("heads_up:incident:{fp}");
                        let cnt_s = occs.len().to_string();
                        let ts_s = latest.to_string();
                        let revision = compute_revision(&["incident", fp, &cnt_s, &ts_s]);
                        let mut actions = Vec::new();
                        append_overlay_actions(&mut actions, &id, &revision, false);
                        incidents.push(HeadsUpItem {
                            id,
                            revision,
                            kind: "incident",
                            source: "flywheel",
                            severity: "warn",
                            title: snippet_line(&format!("Recurring {cls} ({}x)", occs.len()), 120),
                            summary: format!("{} recorded {src_kind} occurrences", occs.len()),
                            at_ms: latest,
                            route: "/?view=flywheel&tab=triage".into(),
                            actions,
                            detail: json!({
                                "fingerprint": fp, "defect_class": cls,
                                "source_kind": src_kind, "count": occs.len(),
                                "last_binding_id": ent.get("last_binding_id"),
                            }),
                        });
                    }
                    incidents.sort_by(|a, b| (Reverse(a.at_ms), &a.id).cmp(&(Reverse(b.at_ms), &b.id)));
                    incidents.truncate(MAX_INCIDENT_ALERTS);
                    heads_up.extend(incidents);
                }
            }
        }
    }
    health_summary
}

pub(super) fn collect_staged_views(
    store: &Store,
    now_ms: i64,
    out: &mut Vec<DecideItem>,
    cacheable: &mut bool,
) {
    let nodes = match store.node_query(NodeQuery {
        tags: vec![VIEW_CLASS_TAG.into()],
        exclude_tags: vec!["status:trashed".into(), "status:deleted".into()],
        limit: Some(MAX_SCAN_NODES),
        ..Default::default()
    }) {
        Ok(v) => v,
        Err(_) => {
            *cacheable = false;
            return;
        }
    };
    for n in nodes {
        if n.deleted {
            continue;
        }
        let lifecycle = non_empty_str(&n.body, "lifecycle").unwrap_or("active");
        if matches!(lifecycle, "trashed" | "deleted") {
            continue;
        }
        let Some(staged_ver) = n.body.get("staged_version").and_then(Value::as_u64).filter(|&v| v > 0)
        else {
            continue;
        };
        let class_id = non_empty_str(&n.body, "id").unwrap_or(&n.id);
        let slug = non_empty_str(&n.body, "slug").unwrap_or(class_id);
        let label = non_empty_str(&n.body, "title").unwrap_or(slug);
        let lkg = n.body.get("lkg_version").and_then(Value::as_u64).unwrap_or(0);
        let sha = non_empty_str(&n.body, "spec_sha256").unwrap_or("");
        let id = format!("approval:view_class:{class_id}");
        let ver_s = n.version.to_string();
        let sv_s = staged_ver.to_string();
        let revision = compute_revision(&["view_class", class_id, &ver_s, &sv_s, sha]);
        let enc = percent_encode_component(class_id);
        let path = format!("/api/views/classes/{enc}/approve-staged");
        let mut approve = action_btn(
            "approve",
            "Approve",
            DoorClass::OneWay,
            "POST",
            path.clone(),
            Some(json!({ "staged_version": staged_ver, "expected_version": n.version })),
            true,
        );
        approve.confirm = Some(BriefConfirm {
            title: format!("Approve widened view '{label}' v{staged_ver}?"),
            message: format!("Promotes staged v{staged_ver} over live v{lkg}."),
            confirm_label: "Approve widening".into(),
        });
        let mut actions = vec![
            approve,
            action_btn(
                "reject",
                "Reject",
                DoorClass::TwoWay,
                "POST",
                path,
                Some(json!({
                    "staged_version": staged_ver,
                    "reject": true,
                    "expected_version": n.version,
                })),
                false,
            ),
        ];
        append_overlay_actions(&mut actions, &id, &revision, true);
        let since_ms = pos_i64(&n.body, "updated_at_ms").unwrap_or(n.updated_at);
        out.push(DecideItem {
            id,
            revision,
            kind: DecideKind::Approval,
            source: "views",
            priority: 1,
            blocks_count: 0,
            since_ms,
            age_ms: now_ms.saturating_sub(since_ms).max(0),
            title: snippet_line(&format!("Approve view widening: {label}"), 120),
            summary: format!("Staged v{staged_ver} awaits capability approval (live v{lkg})"),
            options: Vec::new(),
            default_option: None,
            route: format!("/?view=views&view_id={enc}"),
            links: BriefLinks { class_id: Some(class_id.to_string()), ..BriefLinks::default() },
            reply_target: None,
            actions,
            detail: json!({
                "class_id": class_id, "slug": slug, "lkg_version": lkg,
                "staged_version": staged_ver, "node_version": n.version,
            }),
        });
    }
}

fn diff_review_targets_viewer(
    review: &Map<String, Value>,
    ws: &WaitSummary,
    viewer: &BriefViewer,
) -> Option<bool> {
    if !viewer.is_human || (ws.has_other_human_wait && !ws.has_viewer_wait) {
        return None;
    }
    let attn_ids: BTreeSet<&str> = review
        .get("attention_set")
        .and_then(Value::as_array)
        .map_or_else(BTreeSet::new, |arr| {
            arr.iter().filter_map(|e| non_empty_str(e, "participant_id")).collect()
        });
    let participants = review
        .get("participants")
        .and_then(Value::as_array)
        .map_or(&[][..], Vec::as_slice);
    for p in participants {
        if non_empty_str(p, "kind") != Some("human") {
            continue;
        }
        let pid = non_empty_str(p, "id").unwrap_or("");
        let is_me = non_empty_str(p, "principal").map_or_else(
            || viewer.matches_human_id(pid),
            |pr| viewer.matches_principal(pr),
        );
        if !is_me {
            continue;
        }
        let role = non_empty_str(p, "role").unwrap_or("");
        let is_rev = matches!(role, "reviewer" | "required_reviewer");
        let in_attn = p.get("in_attention").and_then(Value::as_bool) == Some(true)
            || (!pid.is_empty() && attn_ids.contains(pid));
        let pending = non_empty_str(p, "verdict").is_none_or(|v| v == "pending");
        if in_attn || (is_rev && pending) {
            return Some(role == "required_reviewer");
        }
    }
    if ws.has_viewer_wait {
        return Some(false);
    }
    if participants.is_empty()
        && review.get("viewer_relation").and_then(Value::as_str) == Some("incoming")
        && (attn_ids.iter().any(|id| viewer.matches_human_id(id))
            || (attn_ids.is_empty() && viewer.caller.principal == DEFAULT_HUMAN_PRINCIPAL))
    {
        return Some(false);
    }
    None
}

pub(super) struct DiffOut<'a> {
    pub(super) shipped_changes: &'a mut BTreeSet<String>,
    pub(super) decide: &'a mut Vec<DecideItem>,
    pub(super) shipped: &'a mut Vec<ShippedGroup>,
    pub(super) staged: &'a mut Vec<StagedDraftItem>,
    pub(super) cacheable: &'a mut bool,
}

pub(super) fn collect_diff(
    inp: &BriefProjectInput<'_>,
    wm: &WatermarkView,
    waits_by_node: &HashMap<String, Vec<WaitTargetView>>,
    hints: &RecentTaskEventHints,
    out: DiffOut<'_>,
) {
    let DiffOut { shipped_changes, decide, shipped, staged, cacheable } = out;
    let mut reviews = match inp.store.node_query(NodeQuery {
        tags: vec![DIFF_REVIEW_TAG.into()],
        exclude_tags: vec!["status:closed".into()],
        limit: Some(MAX_SCAN_NODES),
        ..Default::default()
    }) {
        Ok(v) => v,
        Err(_) => {
            *cacheable = false;
            Vec::new()
        }
    };
    if !inp.summary_only {
        match inp.store.node_query(NodeQuery {
            tags: vec![DIFF_REVIEW_TAG.into(), "status:closed".into()],
            limit: Some(MAX_SCAN_NODES),
            ..Default::default()
        }) {
            Ok(closed) => reviews.extend(closed),
            Err(_) => *cacheable = false,
        }
    }

    let mut seen_ids = BTreeSet::new();
    let mut matched_decide: Vec<(usize, String)> = Vec::new();
    let mut matched_shipped: Vec<(usize, String)> = Vec::new();
    for n in reviews {
        if n.deleted || !seen_ids.insert(n.id.clone()) {
            continue;
        }
        let Some(rev) = n.body.get("review").and_then(Value::as_object) else { continue };
        let change_key = non_empty_str(&n.body, "change_key").unwrap_or(&n.id);
        let change_ref = rev
            .get("change_ref")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(change_key);
        let state = rev.get("state").and_then(Value::as_str).unwrap_or("pending");
        let route = diff_route(change_ref);
        let at_ms = pos_i64(&n.body, "landed_at_ms")
            .or_else(|| pos_i64(&n.body, "synced_at_ms"))
            .unwrap_or(n.updated_at);

        if state == "landed" {
            if !inp.summary_only
                && at_ms > wm.since_ms
                && shipped_changes.insert(change_ref.to_string())
            {
                let idx = shipped.len();
                let fallback = snippet_line(change_ref, 120);
                shipped.push(ShippedGroup {
                    id: format!("shipped:change:{change_key}"),
                    kind: "change",
                    title: fallback.clone(),
                    count: 1,
                    latest_at_ms: at_ms,
                    route: route.clone(),
                    items: vec![ShippedEntry {
                        id: change_key.to_string(),
                        kind: "change",
                        title: fallback,
                        at_ms,
                        change_ref: Some(change_ref.to_string()),
                        route,
                    }],
                });
                matched_shipped.push((idx, format!("{DIFF_SNAPSHOT_PREFIX}{change_key}")));
            }
            continue;
        }
        if state == "abandoned" || n.has_tag("status:closed") {
            continue;
        }
        let ws = summarize_waits(&n.id, &waits_for_node(&n, waits_by_node), inp.viewer, hints);
        let Some(required) = diff_review_targets_viewer(rev, &ws, inp.viewer) else { continue };
        let latest_rev = rev.get("latest_rev").and_then(Value::as_str).unwrap_or("");
        let status_s = rev.get("status").and_then(Value::as_str).unwrap_or("");
        let unresolved = rev.get("unresolved_count").and_then(Value::as_u64).unwrap_or(0);
        let id = format!("review:diff:{change_key}");
        let un_s = unresolved.to_string();
        let mut attn_parts: Vec<String> = rev
            .get("attention_set")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .map(|e| {
                format!(
                    "{}@{}:{}",
                    non_empty_str(e, "participant_id").unwrap_or(""),
                    e.get("at_ms").and_then(Value::as_i64).unwrap_or(0),
                    non_empty_str(e, "reason").unwrap_or(""),
                )
            })
            .collect();
        if let Some(parts) = rev.get("participants").and_then(Value::as_array) {
            for p in parts {
                if non_empty_str(p, "kind") != Some("human") {
                    continue;
                }
                let pid = non_empty_str(p, "id").unwrap_or("");
                let is_me = non_empty_str(p, "principal").map_or_else(
                    || inp.viewer.matches_human_id(pid),
                    |pr| inp.viewer.matches_principal(pr),
                );
                if is_me {
                    attn_parts.push(format!(
                        "me:{}:{}:{}:{}",
                        non_empty_str(p, "role").unwrap_or(""),
                        non_empty_str(p, "verdict").unwrap_or(""),
                        non_empty_str(p, "verdict_rev").unwrap_or(""),
                        p.get("in_attention").and_then(Value::as_bool) == Some(true),
                    ));
                }
            }
        }
        attn_parts.sort();
        let attn_sig = attn_parts.join("|");
        // Hash actionable review fields (not poll-bumped `n.version`) so routine syncs
        // do not un-dismiss unchanged reviews.
        let revision = compute_revision(&[
            "diff_review",
            change_key,
            state,
            status_s,
            latest_rev,
            &un_s,
            &attn_sig,
            &ws.sig,
        ]);
        let mut actions =
            vec![action_btn("open", "Review", DoorClass::Read, "GET", route.clone(), None, true)];
        append_overlay_actions(&mut actions, &id, &revision, true);
        let summary = if unresolved > 0 {
            format!("{change_ref} · {unresolved} unresolved thread(s)")
        } else {
            format!("{change_ref} · awaiting your review")
        };
        let ext_url = sanitize_triage_https_url(rev.get("external_url").and_then(Value::as_str));
        let idx = decide.len();
        decide.push(DecideItem {
            id,
            revision,
            kind: DecideKind::Review,
            source: "diff",
            priority: if required { 1 } else { 2 },
            blocks_count: 0,
            since_ms: at_ms,
            age_ms: inp.now_ms.saturating_sub(at_ms).max(0),
            title: snippet_line(change_ref, 120),
            summary: snippet_line(&summary, 200),
            options: Vec::new(),
            default_option: None,
            route,
            links: BriefLinks { change_ref: Some(change_ref.to_string()), ..BriefLinks::default() },
            reply_target: None,
            actions,
            detail: json!({
                "change_key": change_key, "change_ref": change_ref,
                "provider": rev.get("provider"), "state": state,
                "latest_rev": latest_rev, "unresolved_count": unresolved,
                "external_url": ext_url,
            }),
        });
        if !inp.summary_only {
            matched_decide.push((idx, format!("{DIFF_SNAPSHOT_PREFIX}{change_key}")));
        }
    }

    if inp.summary_only {
        return;
    }
    let snap_ids: Vec<String> = matched_decide
        .iter()
        .chain(matched_shipped.iter())
        .map(|(_, sid)| sid.clone())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    if !snap_ids.is_empty() {
        match snapshot_nodes_map(inp.store, &snap_ids) {
            Ok(snaps) => {
                for (idx, sid) in matched_decide {
                    if let Some(t) = snaps.get(&sid).and_then(|s| non_empty_str(&s.body, "title")) {
                        decide[idx].title = snippet_line(t, 120);
                    }
                }
                for (idx, sid) in matched_shipped {
                    if let Some(t) = snaps.get(&sid).and_then(|s| non_empty_str(&s.body, "title")) {
                        let clean = snippet_line(t, 120);
                        shipped[idx].title = clean.clone();
                        if let Some(entry) = shipped[idx].items.first_mut() {
                            entry.title = clean;
                        }
                    }
                }
            }
            Err(_) => *cacheable = false,
        }
    }
    let drafts = match inp.store.node_query(NodeQuery {
        tags: vec![DIFF_COMMENT_TAG.into()],
        any_tags: vec![
            "diff:publish:local_draft".into(),
            "diff:publish:remote_draft".into(),
            "diff:publish:publish_failed".into(),
        ],
        limit: Some(MAX_SCAN_NODES),
        ..Default::default()
    }) {
        Ok(v) => v,
        Err(_) => {
            *cacheable = false;
            return;
        }
    };
    for n in drafts {
        if n.deleted {
            continue;
        }
        let pub_state = non_empty_str(&n.body, "publish_state").unwrap_or("");
        if !matches!(pub_state, "local_draft" | "remote_draft" | "publish_failed") {
            continue;
        }
        if let Some(author) = n.body.get("author") {
            if non_empty_str(author, "kind") == Some("human") {
                let is_me = non_empty_str(author, "principal").map_or_else(
                    || non_empty_str(author, "id").is_none_or(|id| inp.viewer.matches_human_id(id)),
                    |pr| inp.viewer.matches_principal(pr),
                );
                if !is_me {
                    continue;
                }
            }
        }
        let change_key = non_empty_str(&n.body, "change_key").unwrap_or(&n.id);
        let change_ref = non_empty_str(&n.body, "change_ref").unwrap_or(change_key);
        let is_reply = n.has_tag("diff:reply") || non_empty_str(&n.body, "parent_id").is_some();
        let body_txt = non_empty_str(&n.body, "body").unwrap_or("Staged draft comment");
        let id = format!("staged:diff:{}", n.id);
        let ver_s = n.version.to_string();
        let revision = compute_revision(&["staged:diff", &n.id, &ver_s, pub_state]);
        let route = diff_route(change_ref);
        let mut actions = vec![action_btn(
            "review_send",
            "Review & send",
            DoorClass::Read,
            "GET",
            route.clone(),
            None,
            true,
        )];
        append_overlay_actions(&mut actions, &id, &revision, false);
        staged.push(StagedDraftItem {
            id,
            revision,
            change_ref: change_ref.to_string(),
            change_key: change_key.to_string(),
            publish_state: pub_state.to_string(),
            is_reply,
            summary: snippet_line(body_txt, 180),
            author: n
                .body
                .pointer("/author/display_name")
                .or_else(|| n.body.pointer("/author/id"))
                .and_then(Value::as_str)
                .map(str::to_string),
            updated_at_ms: pos_i64(&n.body, "updated_at_ms").unwrap_or(n.updated_at),
            route,
            actions,
        });
    }
    staged.sort_by(|a, b| (Reverse(a.updated_at_ms), &a.id).cmp(&(Reverse(b.updated_at_ms), &b.id)));
}

pub(super) fn collect_quota(
    cfg: &ServerConfig,
    store: &Store,
    now_ms: i64,
    heads_up: &mut Vec<HeadsUpItem>,
    next_expiry_ms: &mut Option<i64>,
    cacheable: &mut bool,
) -> Option<BriefQuotaSummary> {
    if let Some(sp) = store.path() {
        let is_tel = sp.file_name().and_then(|n| n.to_str()) == Some(TELEMETRY_DB_FILENAME);
        if !is_tel && !telemetry_db_path_for_store(sp).is_file() {
            return None;
        }
    }
    let dial_cfg = match resolve_quota_dial_config(cfg) {
        Ok(c) => c,
        Err(err) => {
            eprintln!("[ui/brief] warning: failed to resolve quota config: {err}");
            *cacheable = false;
            return None;
        }
    };
    let rows = match list_quota_profiles_readonly(store) {
        Ok(r) => r,
        Err(_) => {
            *cacheable = false;
            return None;
        }
    };
    let mut tight_count = 0usize;
    let mut best: Option<(u8, i16, BriefQuotaSummary)> = None;
    for row in &rows {
        let p = &row.record;
        if !is_quota_profile_visible(p, &dial_cfg.disabled_providers) {
            continue;
        }
        let block_until = p.active_block_until_ms(now_ms);
        record_future_expiry(next_expiry_ms, block_until, now_ms);
        if p.updated_ms > 0 && !p.is_purely_unmetered() {
            let stale_at = p.updated_ms.saturating_add(p.effective_stale_after_ms()).saturating_add(1);
            record_future_expiry(next_expiry_ms, Some(stale_at), now_ms);
        }
        for c in &p.constraints {
            record_future_expiry(next_expiry_ms, c.reset_at_ms(), now_ms);
        }
        let Some((rank, top)) = evaluate_quota_profile(p, now_ms) else { continue };
        let (used_pct, window, health) = (top.pct, top.window, top.health);
        let remaining_pct = used_pct.map(|u| 100u8.saturating_sub(u));
        let label = if p.display_name.trim().is_empty() {
            p.bucket_key.clone()
        } else {
            p.display_name.trim().to_string()
        };
        if matches!(health, "blocked" | "exhausted" | "danger" | "warn") {
            tight_count += 1;
            let id = format!("heads_up:quota:{}", p.bucket_key);
            let pct_s = used_pct.map_or_else(String::new, |u| u.to_string());
            let block_s = block_until.unwrap_or(0).to_string();
            let revision =
                compute_revision(&["quota", &p.bucket_key, health, &pct_s, &window, &block_s]);
            let route = format!("/?view=quota&focus={}", percent_encode_component(&p.bucket_key));
            let title = match remaining_pct {
                Some(rem) => format!("Quota at {rem}% remaining on {label}"),
                None => format!("Quota {health} on {label}"),
            };
            let summary = if window.is_empty() {
                format!("Status: {health}")
            } else {
                format!("Status: {health} ({window} window)")
            };
            let mut actions =
                vec![action_btn("open", "Open", DoorClass::Read, "GET", route.clone(), None, true)];
            append_overlay_actions(&mut actions, &id, &revision, false);
            heads_up.push(HeadsUpItem {
                id,
                revision,
                kind: "quota",
                source: "models",
                severity: if health == "warn" { "warn" } else { "danger" },
                title: snippet_line(&title, 120),
                summary,
                at_ms: if p.updated_ms > 0 { p.updated_ms } else { now_ms },
                route,
                actions,
                detail: json!({
                    "bucket_key": p.bucket_key, "used_pct": used_pct,
                    "remaining_pct": remaining_pct, "window": window, "health": health,
                }),
            });
        }
        let pct_ord = used_pct.map_or(-1_i16, i16::from);
        let replace = best.as_ref().is_none_or(|(br, bp, bs)| {
            (rank, Reverse(pct_ord), p.bucket_key.as_str())
                < (*br, Reverse(*bp), bs.bucket_key.as_str())
        });
        if replace {
            best = Some((
                rank,
                pct_ord,
                BriefQuotaSummary {
                    bucket_key: p.bucket_key.clone(),
                    label,
                    used_pct,
                    remaining_pct,
                    window,
                    health,
                    tight_count: 0,
                },
            ));
        }
    }
    best.map(|(_, _, mut q)| {
        q.tight_count = tight_count;
        q
    })
}

/// Validates and watermark-fences a single `brief_note` Store node.
/// Returns `Some((viewer_specific, narrative, expires_at_ms))` when eligible.
pub(in crate::brief_rpc) fn validate_brief_note(
    node: &Node,
    store_id: &str,
    viewer: &BriefViewer,
    wm: &WatermarkView,
    head_seq: u64,
    now_ms: i64,
) -> Option<(bool, BriefNarrative, Option<i64>)> {
    if node.deleted
        || !node.has_tag(BRIEF_NOTE_NODE_KIND)
        || node.has_tag("tainted")
        || node.has_tag("untrusted")
        || node.body.get("tainted").and_then(Value::as_bool) == Some(true)
    {
        return None;
    }
    if let Some(sv) = node.body.get("schema_version").filter(|v| !v.is_null()) {
        if sv.as_u64() != Some(u64::from(BRIEF_SCHEMA_VERSION)) {
            return None;
        }
    }
    if let Some(raw_sid) = node.body.get("store_id").filter(|v| !v.is_null()) {
        let ns = raw_sid.as_str()?.trim();
        if ns.is_empty() || ns != store_id {
            return None;
        }
    }
    let viewer_specific = if let Some(raw_p) = node.body.get("principal").filter(|v| !v.is_null()) {
        let np = raw_p.as_str()?.trim();
        if np.is_empty() || (np != viewer.principal && !viewer.matches_principal(np)) {
            return None;
        }
        true
    } else {
        false
    };
    let summary = non_empty_str(&node.body, "summary")?;
    if summary.chars().count() > MAX_NOTE_SUMMARY_CHARS
        || summary.chars().any(|c| c.is_control() && c != '\n' && c != '\t')
    {
        return None;
    }
    let mut highlights = Vec::new();
    if let Some(raw_hl) = node.body.get("highlights").filter(|v| !v.is_null()) {
        let arr = raw_hl.as_array()?;
        if arr.len() > MAX_NOTE_HIGHLIGHTS {
            return None;
        }
        for item in arr {
            let s = item.as_str()?.trim();
            if s.is_empty()
                || s.chars().count() > MAX_NOTE_HIGHLIGHT_CHARS
                || s.chars().any(char::is_control)
            {
                return None;
            }
            highlights.push(s.to_string());
        }
    }
    let as_of_ms = pos_i64(&node.body, "as_of_ms")?;
    if as_of_ms <= wm.since_ms || as_of_ms > now_ms.saturating_add(NOTE_CLOCK_SKEW_MS) {
        return None;
    }
    let as_of_seq = match node.body.get("as_of_seq").filter(|v| !v.is_null()) {
        None => None,
        Some(v) => Some(v.as_u64()?),
    };
    if let Some(seq) = as_of_seq {
        if seq > head_seq || wm.since_seq.is_some_and(|ws| seq <= ws) {
            return None;
        }
    }
    let since_ms = match node.body.get("since_ms").filter(|v| !v.is_null()) {
        None => None,
        Some(v) => Some(v.as_i64()?),
    };
    if since_ms.is_some_and(|s| s < wm.since_ms || s > as_of_ms) {
        return None;
    }
    let since_seq = match node.body.get("since_seq").filter(|v| !v.is_null()) {
        None => None,
        Some(v) => Some(v.as_u64()?),
    };
    if let Some(ss) = since_seq {
        if wm.since_seq.is_some_and(|ws| ss < ws) || as_of_seq.is_some_and(|a| ss > a) {
            return None;
        }
    }
    let expires_at_ms = match node.body.get("expires_at_ms").filter(|v| !v.is_null()) {
        None => None,
        Some(v) => Some(v.as_i64()?),
    };
    if expires_at_ms.is_some_and(|exp| now_ms >= exp) {
        return None;
    }
    let owner = node.owner.trim();
    let author = if !owner.is_empty() {
        owner
    } else {
        non_empty_str(&node.body, "author").unwrap_or("")
    }
    .to_string();
    Some((
        viewer_specific,
        BriefNarrative {
            id: node.id.clone(),
            version: node.version,
            summary: summary.to_string(),
            highlights,
            author,
            as_of_ms,
            as_of_seq,
            since_ms,
            since_seq,
        },
        expires_at_ms,
    ))
}

pub(super) fn select_narrative(
    inp: &BriefProjectInput<'_>,
    wm: &WatermarkView,
    next_expiry_ms: &mut Option<i64>,
    cacheable: &mut bool,
) -> Option<BriefNarrative> {
    let nodes = match inp.store.node_query(NodeQuery {
        tags: vec![BRIEF_NOTE_NODE_KIND.into()],
        limit: Some(MAX_BRIEF_NOTES),
        ..Default::default()
    }) {
        Ok(v) => v,
        Err(_) => {
            *cacheable = false;
            return None;
        }
    };
    let mut best: Option<(bool, BriefNarrative, Option<i64>)> = None;
    for n in &nodes {
        let Some(cand) =
            validate_brief_note(n, inp.store_id, inp.viewer, wm, inp.head_seq, inp.now_ms)
        else {
            continue;
        };
        let replace = best.as_ref().is_none_or(|cur| {
            (cand.0, cand.1.as_of_ms, cand.1.as_of_seq.unwrap_or(0), cand.1.version, &cand.1.id)
                > (cur.0, cur.1.as_of_ms, cur.1.as_of_seq.unwrap_or(0), cur.1.version, &cur.1.id)
        });
        if replace {
            best = Some(cand);
        }
    }
    if let Some((_, narr, exp)) = best {
        record_future_expiry(next_expiry_ms, exp, inp.now_ms);
        Some(narr)
    } else {
        None
    }
}

pub(super) fn collect_shipped_tasks_and_goals(
    store: &Store,
    tidx: &TaskIndex,
    wm: &WatermarkView,
    shipped_changes: &mut BTreeSet<String>,
    shipped: &mut Vec<ShippedGroup>,
    counts: &mut InMotionCounts,
) -> Result<Vec<BriefGoalRollup>, ApiErr> {
    let (mut active, mut running, mut in_review, mut queued, mut approved, mut blocked) =
        (0, 0, 0, 0, 0, 0);
    let mut goal_nodes = Vec::new();
    let mut missing_ids = BTreeSet::new();
    for n in tidx.active.values() {
        let st = status_of_node(n);
        let st_raw = status_of(&n.tags, &n.body).unwrap_or_else(|| st.as_str().to_string());
        if is_task_stopped_node(n, &st_raw) {
            continue;
        }
        if tidx.is_container(n) {
            goal_nodes.push(n);
            if let Some(kids) = tidx.graph.children_by_parent.get(&n.id) {
                for cid in kids {
                    if !tidx.active.contains_key(cid) && !tidx.done.contains_key(cid) {
                        missing_ids.insert(cid.clone());
                    }
                }
            }
            continue;
        }
        active += 1;
        match st {
            TaskStatus::InProgress => running += 1,
            TaskStatus::InReview => in_review += 1,
            TaskStatus::Todo => queued += 1,
            TaskStatus::Approved => approved += 1,
            TaskStatus::Blocked => blocked += 1,
            TaskStatus::NeedsDecision | TaskStatus::Done | TaskStatus::Archived => {}
        }
    }
    counts.active = Some(active);
    counts.running = Some(running);
    counts.in_review = Some(in_review);
    counts.queued = Some(queued);
    counts.approved = Some(approved);
    counts.blocked = Some(blocked);

    let mut recent_done = Vec::new();
    for n in tidx.done.values() {
        let Some(at_ms) = completed_at_ms_of(n) else { continue };
        if at_ms <= wm.since_ms {
            continue;
        }
        if let Some(pid) = tidx.graph.parent_by_child.get(&n.id) {
            if !tidx.active.contains_key(pid) && !tidx.done.contains_key(pid) {
                missing_ids.insert(pid.clone());
            }
        }
        recent_done.push((n, at_ms));
    }
    let extra = if missing_ids.is_empty() {
        BTreeMap::new()
    } else {
        let ids: Vec<String> = missing_ids.into_iter().collect();
        snapshot_nodes_map(store, &ids).map_err(internal_err)?
    };
    let lookup = |id: &str| tidx.active.get(id).or_else(|| tidx.done.get(id)).or_else(|| extra.get(id));

    let mut by_goal: BTreeMap<String, Vec<ShippedEntry>> = BTreeMap::new();
    let mut standalone = Vec::new();
    for (n, at_ms) in recent_done {
        let title = snippet_line(non_empty_str(&n.body, "title").unwrap_or(&n.id), 120);
        let change_ref = project_task_change(n, None, 0).and_then(|c| c.submitted_change);
        if let Some(ref c) = change_ref {
            shipped_changes.insert(c.clone());
        }
        let entry = ShippedEntry {
            id: n.id.clone(),
            kind: "task",
            title,
            at_ms,
            change_ref,
            route: task_route(&n.id),
        };
        if let Some(pid) = tidx
            .graph
            .parent_by_child
            .get(&n.id)
            .filter(|pid| lookup(pid).is_some_and(|p| !p.deleted))
        {
            by_goal.entry(pid.clone()).or_default().push(entry);
        } else {
            standalone.push(entry);
        }
    }
    for (pid, mut items) in by_goal.iter().map(|(k, v)| (k.clone(), v.clone())) {
        items.sort_by(|a, b| (Reverse(a.at_ms), &a.id).cmp(&(Reverse(b.at_ms), &b.id)));
        let latest_at_ms = items.first().map_or(0, |e| e.at_ms);
        let title = lookup(&pid)
            .and_then(|p| non_empty_str(&p.body, "title"))
            .map(|s| snippet_line(s, 120))
            .unwrap_or_else(|| pid.clone());
        shipped.push(ShippedGroup {
            id: format!("shipped:goal:{pid}"),
            kind: "goal",
            title,
            count: items.len(),
            latest_at_ms,
            route: task_route(&pid),
            items,
        });
    }
    for entry in standalone {
        if by_goal.contains_key(&entry.id) {
            continue;
        }
        shipped.push(ShippedGroup {
            id: format!("shipped:task:{}", entry.id),
            kind: "task",
            title: entry.title.clone(),
            count: 1,
            latest_at_ms: entry.at_ms,
            route: entry.route.clone(),
            items: vec![entry],
        });
    }

    let mut goals = Vec::new();
    for g in goal_nodes {
        let (mut done_n, mut active_n) = (0usize, 0usize);
        if let Some(kids) = tidx.graph.children_by_parent.get(&g.id) {
            for cid in kids {
                let Some(cn) = lookup(cid) else { continue };
                if cn.deleted
                    || !has_tag(&cn.tags, TAG_TASK)
                    || has_tag(&cn.tags, TAG_SUPERSEDED)
                    || is_cancelled_task(cn)
                {
                    continue;
                }
                let st = status_of_node(cn);
                if st == TaskStatus::Done {
                    done_n += 1;
                } else if !st.is_terminal() {
                    active_n += 1;
                }
            }
        }
        goals.push(BriefGoalRollup {
            id: g.id.clone(),
            title: snippet_line(non_empty_str(&g.body, "title").unwrap_or(&g.id), 120),
            status: status_of_node(g).as_str().to_string(),
            priority: priority_of(g, 2),
            done: done_n,
            active: active_n,
            total: done_n + active_n,
            route: task_route(&g.id),
        });
    }
    goals.sort_by(|a, b| (a.priority, &a.id).cmp(&(b.priority, &b.id)));
    goals.truncate(MAX_GOALS);
    Ok(goals)
}

pub(super) fn collect_resolved_threads(
    inp: &BriefProjectInput<'_>,
    wm: &WatermarkView,
    active_wait_nodes: &BTreeSet<String>,
    active_wait_threads: &BTreeSet<String>,
    shipped: &mut Vec<ShippedGroup>,
    cacheable: &mut bool,
) {
    if !inp.viewer.is_human {
        return;
    }
    let since_seq = inp.head_seq.saturating_sub(RECENT_EVENT_TAIL);
    let events = match inp.store.events_since(since_seq, Some(RECENT_EVENT_TAIL as usize)) {
        Ok(v) => v,
        Err(_) => {
            *cacheable = false;
            return;
        }
    };
    let mut resolved_at: BTreeMap<String, i64> = BTreeMap::new();
    for ev in events {
        if ev.kind != EVENT_WAIT_RESOLVED {
            continue;
        }
        let after_wm = match wm.since_seq {
            Some(ws) => ev.seq > ws && ev.created_at >= wm.since_ms,
            None => ev.created_at > wm.since_ms,
        };
        if !after_wm {
            continue;
        }
        if let Some(reason) = non_empty_str(&ev.payload, "reason") {
            if matches!(reason, "cancelled" | "canceled" | "superseded") {
                continue;
            }
        }
        let Some(wt_raw) = non_empty_str(&ev.payload, "wait_target") else { continue };
        let Ok(wt) = WaitTarget::parse(wt_raw) else { continue };
        if !inp.viewer.matches_wait_target(&wt) {
            continue;
        }
        let Some(nid) = strip_node_ref(&ev.target) else { continue };
        if active_wait_nodes.contains(&nid) {
            continue;
        }
        resolved_at
            .entry(nid)
            .and_modify(|cur| *cur = (*cur).max(ev.created_at))
            .or_insert(ev.created_at);
    }
    if resolved_at.is_empty() {
        return;
    }
    let ids: Vec<String> = resolved_at.keys().cloned().collect();
    let Ok(nodes) = snapshot_nodes_map(inp.store, &ids) else {
        *cacheable = false;
        return;
    };
    let mut by_thread: BTreeMap<String, (i64, String)> = BTreeMap::new();
    for (nid, at_ms) in resolved_at {
        let Some(n) = nodes.get(&nid).filter(|n| !n.deleted) else { continue };
        if !(n.has_tag(MESSAGE_TAG) || n.has_tag("post"))
            || n.has_tag(DIFF_COMMENT_TAG)
            || n.has_tag(DIFF_REVIEW_TAG)
            || n.has_tag(INBOX_NODE_KIND)
            || has_tag(&n.tags, TAG_TASK)
        {
            continue;
        }
        let th = non_empty_str(&n.body, "thread_id")
            .and_then(strip_node_ref)
            .unwrap_or_else(|| n.id.clone());
        if active_wait_threads.contains(&th) {
            continue;
        }
        let title = non_empty_str(&n.body, "title")
            .or_else(|| non_empty_str(&n.body, "body"))
            .or_else(|| non_empty_str(&n.body, "text"))
            .map(|s| snippet_line(s, 120))
            .unwrap_or_else(|| format!("Resolved thread {th}"));
        match by_thread.get_mut(&th) {
            Some((cur_ts, cur_title)) if at_ms > *cur_ts => {
                *cur_ts = at_ms;
                *cur_title = title;
            }
            None => {
                by_thread.insert(th, (at_ms, title));
            }
            _ => {}
        }
    }
    for (th, (at_ms, title)) in by_thread {
        let route = thread_route(&th);
        shipped.push(ShippedGroup {
            id: format!("shipped:thread:{th}"),
            kind: "resolved_thread",
            title: title.clone(),
            count: 1,
            latest_at_ms: at_ms,
            route: route.clone(),
            items: vec![ShippedEntry {
                id: th,
                kind: "resolved_thread",
                title,
                at_ms,
                change_ref: None,
                route,
            }],
        });
    }
}

pub(super) fn enabled_view_links(p: BriefPlugins) -> Vec<BriefViewLink> {
    let mut links = Vec::new();
    for (on, view, label, href) in [
        (p.tasks, "tasks", "Tasks", "/?view=tasks"),
        (p.flywheel, "flywheel", "Flywheel", "/?view=flywheel"),
        (p.diff, "diff", "Diff", "/?view=diff"),
        (p.swarm, "agents", "Agents", "/?view=agents"),
        (p.models, "quota", "Quota", "/?view=quota"),
        (p.views, "views", "Views", "/?view=views"),
    ] {
        if on {
            links.push(BriefViewLink { view, label, href });
        }
    }
    links
}

