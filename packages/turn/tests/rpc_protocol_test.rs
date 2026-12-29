//! Protocol schema additive-compatibility and handshake tests for `impromptu_turn::plugin`.

use impromptu_core::rpc::{check_schema_compatible, MethodSpec, SchemaDir};
use serde_json::Value;

fn check_protocol_schema_compatible(baseline: &Value, current: &Value) -> Result<(), String> {
    let base_ver = baseline["rpc_version"].as_u64().ok_or("baseline missing rpc_version")?;
    let cur_ver = current["rpc_version"].as_u64().ok_or("current missing rpc_version")?;
    if cur_ver < base_ver {
        return Err(format!("rpc_version regressed from {base_ver} to {cur_ver}"));
    }
    if cur_ver > base_ver {
        return Ok(());
    }
    let base_methods = baseline["rpc_methods"].as_array().ok_or("baseline missing rpc_methods")?;
    let cur_methods = current["rpc_methods"].as_array().ok_or("current missing rpc_methods")?;
    let cur_map: std::collections::BTreeMap<&str, &Value> =
        cur_methods.iter().filter_map(|m| m["method"].as_str().map(|n| (n, m))).collect();
    for bm in base_methods {
        let name = bm["method"].as_str().ok_or("baseline method missing name")?;
        let cm = cur_map.get(name).ok_or_else(|| format!("RPC method '{name}' removed without version bump"))?;
        for key in ["output_schema", "chunk_schema"] {
            if bm.get(key).is_some_and(|v| !v.is_null()) != cm.get(key).is_some_and(|v| !v.is_null()) {
                return Err(format!("method '{name}' changed {key} presence without version bump"));
            }
        }
        check_schema_compatible(&format!("{name}.input"), &bm["input_schema"], &cm["input_schema"], SchemaDir::Input)?;
        for (key, lbl) in [("output_schema", "output"), ("chunk_schema", "chunk")] {
            if !bm[key].is_null() {
                check_schema_compatible(&format!("{name}.{lbl}"), &bm[key], &cm[key], SchemaDir::Output)?;
            }
        }
    }
    check_schema_compatible("manifest", &baseline["manifest"], &current["manifest"], SchemaDir::Input)?;
    check_schema_compatible("capability", &baseline["capability"], &current["capability"], SchemaDir::Input)
}


#[test]
fn core_plugin_rpc_schema_v1_additive_compatibility() {
    let mut baseline: Value = serde_json::from_str(include_str!("../../../core/tests/rpc_schema_v1.json")).unwrap();
    // Domain RPC contracts moved to their owning plugin crates (CL-5 / kn-039812 v3);
    // host keeps checking strict v1 additive compatibility for all core lifecycle/model/event methods.
    if let Some(methods) = baseline["rpc_methods"].as_array_mut() {
        methods.retain(|m| {
            let name = m["method"].as_str().unwrap_or("");
            !name.starts_with("store/")
                && !name.starts_with("tape/")
                && !matches!(name, "context/compact" | "skill/read" | "widget/action")
        });
    }
    let current = impromptu_turn::plugin::protocol_schema();
    if let Err(err) = check_protocol_schema_compatible(&baseline, &current) {
        panic!("breaking core::rpc schema change under CORE_PLUGIN_RPC_VERSION={}: {err}", current["rpc_version"]);
    }
}


#[test]
fn host_methods_does_not_advertise_domain_ui_prompt_method() {
    use impromptu_turn::plugin::host_methods;

    assert!(
        !host_methods().iter().any(|m| m.method == "ui/prompt"),
        "host_methods() must not advertise unimplemented/domain ui/prompt dispatcher"
    );
}

#[test]
fn validate_hello_methods_accepts_older_v1_hello_without_optional_omnibox_fields() {
    let baseline: Value = serde_json::from_str(include_str!("../../../core/tests/rpc_schema_v1.json")).unwrap();
    let old_hello = baseline["rpc_methods"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["method"] == "plugin/hello")
        .unwrap()
        .clone();
    let old_hello_spec: MethodSpec =
        serde_json::from_value(old_hello).unwrap();
    let shut_spec = impromptu_turn::plugin::contract_method_spec("plugin/shutdown").unwrap();

    impromptu_turn::plugin::validate_hello_methods("legacy_v1", &[old_hello_spec, shut_spec])
        .expect("older v1 HelloReply without optional commands/objects must remain compatible");

    let mut bad_hello = impromptu_turn::plugin::contract_method_spec("plugin/hello").unwrap();
    bad_hello.output_schema = Some(serde_json::json!({}));
    assert!(
        impromptu_turn::plugin::validate_hello_methods(
            "broken",
            &[bad_hello, impromptu_turn::plugin::contract_method_spec("plugin/shutdown").unwrap()],
        )
        .is_err(),
        "empty HelloReply output_schema must still be rejected as drift"
    );
}

#[test]
fn tool_call_and_event_envelopes_carry_turn_store_out_of_band_without_mutating_args() {
    use impromptu_core::plugin::lifecycle::{EventEnvelope, ToolCallEnvelope};
    use impromptu_turn::plugin::EventParams;
    use serde_json::json;
    use std::collections::BTreeMap;

    let scope = json!({
        "origin_alias": "team-a",
        "origin_uid": "",
        "origin_profile": "shared",
        "origin_remote": true,
        "allowed_read": ["team-a"],
        "allowed_write": ["team-a"],
        "provenance": "request",
    });
    let mut trusted = BTreeMap::new();
    trusted.insert("turn_store".into(), scope.clone());

    let args = json!({ "b": 2, "a": "x", "turn_store": { "origin_alias": "personal" } });
    let expected_args = serde_json::to_string(&args).unwrap();
    let call = ToolCallEnvelope {
        name: "probe".into(),
        args: args.clone(),
        turn: 3,
        trusted: trusted.clone(),
    };
    let wire = serde_json::to_string(&call).unwrap();
    assert!(wire.contains(&format!("\"args\":{expected_args}")), "{wire}");
    let decoded: ToolCallEnvelope = serde_json::from_str(&wire).unwrap();
    assert_eq!(decoded.args, args);
    assert!(decoded.args.get("store").is_none());
    assert_eq!(decoded.trusted.get("turn_store"), Some(&scope));

    let params = EventParams {
        kind: "turn.start".into(),
        turn: 3,
        payload: json!({ "turn": 3 }),
        state: None,
        state_meta: None,
    };
    let ev = EventEnvelope::from_parts(&params, trusted);
    let ev_wire = serde_json::to_string(&ev).unwrap();
    let ev_decoded: EventEnvelope = serde_json::from_str(&ev_wire).unwrap();
    assert_eq!(ev_decoded.trusted.get("turn_store"), Some(&scope));
    assert!(ev_decoded.payload.get("store").is_none());
}
