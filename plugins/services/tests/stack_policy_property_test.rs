//! Deterministic property-based tests (`proptest`) exercising `impromptu_core::stack` layer
//! merging, `PinnedPolicyGroup` survival under arbitrary shadowing, unprivileged mutation
//! guards, and `impromptu_services::ToolPolicy` + `DoorClass` monotonic composition without
//! modifying `core/` or `imp/`.

use impromptu_core::stack::{
    enforce_stack_mutation_policy, is_pinned_policy_group, merge_config_leaf_keys, resolve_stack,
    validate_pinned_policies_unmodified, EmbeddedBaseManifest, PolicyMutationRequest, StackEntry,
};
use impromptu_services::policy::{parse_door_class_strict, RoleToolPolicyConfig, ToolPolicy};
use impromptu_turn::{DoorClass, ToolCall, TurnState};
use proptest::prelude::*;
use proptest::test_runner::{Config, RngAlgorithm, RngSeed, TestRunner};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;

const SEED_MERGE: u64 = 0x5E20_0001_2026_1222;
const SEED_STACK: u64 = 0x5E20_0002_2026_1222;
const SEED_POLICY: u64 = 0x5E20_0003_2026_1222;

const PLUGIN_NAMES: [&str; 2] = ["alpha", "beta"];
const POLICY_GROUPS: [&str; 2] = ["guard_a", "guard_b"];
const CAP_GROUPS: [&str; 2] = ["cap_x", "cap_y"];
const TOOL_NAMES: [&str; 5] = [
    "read_file",
    "edit_file",
    "run_shell_command",
    "store_reply",
    "return_output",
];

const EMBEDDED_ALPHA: &str = r#"
name = "alpha"
cmd = ["alpha-base"]

[[groups]]
name = "guard_a"
kind = "policy"
level = 0
"#;

fn run_seeded<S, F>(name: &str, default_seed: u64, cases: u32, strategy: S, test: F)
where
    S: Strategy,
    F: Fn(S::Value) -> Result<(), TestCaseError>,
{
    let seed = std::env::var("PROPTEST_RNG_SEED")
        .ok()
        .and_then(|raw| raw.trim().parse::<u64>().ok())
        .unwrap_or(default_seed);
    let config = Config {
        cases,
        max_shrink_iters: 256,
        failure_persistence: None,
        rng_algorithm: RngAlgorithm::ChaCha,
        rng_seed: RngSeed::Fixed(seed),
        ..Config::default()
    };
    let mut runner = TestRunner::new(config);
    if let Err(err) = runner.run(&strategy, test) {
        panic!("{name} failed (replay with PROPTEST_RNG_SEED={seed}): {err}");
    }
}

fn arb_cfg_value() -> impl Strategy<Value = Value> {
    let leaf = prop_oneof![
        Just(Value::Null),
        any::<bool>().prop_map(Value::Bool),
        (-5i64..=5).prop_map(|n| json!(n)),
        prop_oneof![Just("u"), Just("v"), Just("")].prop_map(|s| json!(s)),
        prop::collection::vec(0i64..=3, 0..=3).prop_map(|v| json!(v)),
    ];
    leaf.prop_recursive(3, 24, 4, |inner| {
        prop::collection::btree_map(
            prop_oneof![Just("k1"), Just("k2"), Just("k3")],
            inner,
            0..=3,
        )
        .prop_map(|m| {
            let mut map = Map::new();
            for (k, v) in m {
                map.insert(k.to_string(), v);
            }
            Value::Object(map)
        })
    })
}

fn arb_cfg_object() -> impl Strategy<Value = Value> {
    prop::collection::btree_map(
        prop_oneof![Just("k1"), Just("k2"), Just("k3")],
        arb_cfg_value(),
        0..=3,
    )
    .prop_map(|m| {
        let mut map = Map::new();
        for (k, v) in m {
            map.insert(k.to_string(), v);
        }
        Value::Object(map)
    })
}

fn merged(a: &Value, b: &Value) -> Value {
    let mut out = a.clone();
    merge_config_leaf_keys(&mut out, b);
    out
}

fn get_path<'a>(root: &'a Value, path: &[String]) -> Option<&'a Value> {
    let mut cur = root;
    for seg in path {
        cur = cur.as_object()?.get(seg)?;
    }
    Some(cur)
}

fn collect_non_object_leaves(val: &Value, prefix: &mut Vec<String>, out: &mut Vec<(Vec<String>, Value)>) {
    match val {
        Value::Object(map) => {
            for (k, v) in map {
                prefix.push(k.clone());
                collect_non_object_leaves(v, prefix, out);
                prefix.pop();
            }
        }
        other => out.push((prefix.clone(), other.clone())),
    }
}

fn same_shape(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Object(ma), Value::Object(mb)) => ma
            .iter()
            .all(|(k, va)| mb.get(k).is_none_or(|vb| same_shape(va, vb))),
        (Value::Object(_), _) | (_, Value::Object(_)) => false,
        _ => true,
    }
}

#[test]
fn services_prop_merge_config_leaf_keys_laws() {
    run_seeded(
        "services_prop_merge_config_leaf_keys_laws",
        SEED_MERGE,
        256,
        (arb_cfg_object(), arb_cfg_object(), arb_cfg_object()),
        |(a, b, c)| {
            let empty = json!({});
            prop_assert_eq!(merged(&a, &empty), a.clone());
            prop_assert_eq!(merged(&empty, &a), a.clone());
            prop_assert_eq!(merged(&a, &a), a.clone());
            // Deep leaf-key merge is associative whenever shared paths stay shape-consistent
            // (object vs. non-object); a middle non-object layer acts as a reset barrier that
            // replaces a lower object before an upper object is applied (tested explicitly below).
            if same_shape(&a, &b) && same_shape(&b, &c) && same_shape(&a, &c) {
                prop_assert_eq!(merged(&merged(&a, &b), &c), merged(&a, &merged(&b, &c)));
            }

            let ab = merged(&a, &b);
            let mut b_leaves = Vec::new();
            collect_non_object_leaves(&b, &mut Vec::new(), &mut b_leaves);
            for (path, val) in b_leaves {
                prop_assert_eq!(get_path(&ab, &path), Some(&val));
            }
            let mut a_leaves = Vec::new();
            collect_non_object_leaves(&a, &mut Vec::new(), &mut a_leaves);
            for (path, val) in a_leaves {
                let mut shadowed = false;
                for depth in 1..=path.len() {
                    if let Some(bv) = get_path(&b, &path[..depth]) {
                        if depth == path.len() || !bv.is_object() {
                            shadowed = true;
                            break;
                        }
                    }
                }
                if !shadowed {
                    prop_assert_eq!(get_path(&ab, &path), Some(&val));
                }
            }
            Ok(())
        },
    );

    // Explicit scalar-barrier check matching bottom-to-top left-fold in `resolve_stack`.
    let base = json!({"k1": {"nested": 1}});
    let barrier = json!({"k1": null});
    let top = json!({"k1": {}});
    assert_eq!(merged(&merged(&base, &barrier), &top), json!({"k1": {}}));
    assert_eq!(merged(&base, &merged(&barrier, &top)), json!({"k1": {"nested": 1}}));
}

#[derive(Debug, Clone)]
enum PluginLayerSpec {
    Absent,
    DeclarativeSkill,
    Manifest {
        cmd: Option<String>,
        policies: Vec<(usize, u8)>,
        caps: Vec<usize>,
    },
}

#[derive(Debug, Clone)]
struct LayerSpec {
    plugins: [PluginLayerSpec; 2],
    cfg_a: Option<i64>,
    cfg_b: Option<i64>,
    cfg_arr: Option<Vec<i64>>,
    nested_stack: bool,
    disable_plugin: Option<usize>,
}

fn arb_plugin_layer() -> impl Strategy<Value = PluginLayerSpec> {
    prop_oneof![
        3 => Just(PluginLayerSpec::Absent),
        1 => Just(PluginLayerSpec::DeclarativeSkill),
        4 => (
            prop::option::of(prop_oneof![Just("bin-1".to_string()), Just("bin-2".to_string())]),
            prop::collection::vec((0usize..POLICY_GROUPS.len(), 1u8..=9), 0..=2),
            prop::collection::vec(0usize..CAP_GROUPS.len(), 0..=2),
        )
            .prop_map(|(cmd, policies, caps)| PluginLayerSpec::Manifest { cmd, policies, caps }),
    ]
}

fn arb_layer() -> impl Strategy<Value = LayerSpec> {
    (
        arb_plugin_layer(),
        arb_plugin_layer(),
        prop::option::of(0i64..=5),
        prop::option::of(0i64..=5),
        prop::option::of(prop::collection::vec(0i64..=3, 0..=2)),
        any::<bool>(),
        prop::option::of(0usize..PLUGIN_NAMES.len()),
    )
        .prop_map(|(p0, p1, cfg_a, cfg_b, cfg_arr, nested_stack, disable_plugin)| LayerSpec {
            plugins: [p0, p1],
            cfg_a,
            cfg_b,
            cfg_arr,
            nested_stack,
            disable_plugin,
        })
}

#[test]
fn services_prop_stack_pinned_policies_survive_shadowing_and_mutations() {
    run_seeded(
        "services_prop_stack_pinned_policies_survive_shadowing_and_mutations",
        SEED_STACK,
        64,
        (any::<bool>(), prop::collection::vec(arb_layer(), 1..=4)),
        |(with_embedded, layers)| {
            let tmp = tempfile::tempdir().unwrap();
            let mut entries = Vec::new();
            let mut expected_pinned: BTreeMap<(String, String), (String, u8)> = BTreeMap::new();
            type ProviderChain = Vec<(String, Option<Vec<String>>)>;
            let mut expected_providers: BTreeMap<String, ProviderChain> =
                BTreeMap::new();
            let mut expected_cfg = json!({});
            let mut expected_nested_diags = 0usize;

            let embedded = if with_embedded {
                entries.push(StackEntry {
                    label: "base".into(),
                    path: None,
                    base_rev: Some("rev-0".into()),
                    embedded: true,
                });
                expected_pinned.insert(
                    ("alpha".into(), "guard_a".into()),
                    ("base".into(), 0),
                );
                expected_providers
                    .entry("alpha".into())
                    .or_default()
                    .push(("base".into(), Some(vec!["alpha-base".into()])));
                vec![EmbeddedBaseManifest {
                    name: "alpha".into(),
                    manifest_toml: EMBEDDED_ALPHA,
                    base_rev: Some("rev-0".into()),
                }]
            } else {
                Vec::new()
            };

            for (idx, layer) in layers.iter().enumerate() {
                let label = format!("layer-{idx}");
                let ldir = tmp.path().join(&label);
                fs::create_dir_all(&ldir).unwrap();

                let mut cfg_toml = String::new();
                let mut layer_json = Map::new();
                let mut section = Map::new();
                if let Some(a) = layer.cfg_a {
                    section.insert("a".into(), json!(a));
                }
                if let Some(b) = layer.cfg_b {
                    section.insert("b".into(), json!(b));
                }
                if let Some(ref arr) = layer.cfg_arr {
                    section.insert("arr".into(), json!(arr));
                }
                if !section.is_empty() {
                    cfg_toml.push_str("[section]\n");
                    if let Some(a) = layer.cfg_a {
                        cfg_toml.push_str(&format!("a = {a}\n"));
                    }
                    if let Some(b) = layer.cfg_b {
                        cfg_toml.push_str(&format!("b = {b}\n"));
                    }
                    if let Some(ref arr) = layer.cfg_arr {
                        cfg_toml.push_str(&format!("arr = {arr:?}\n"));
                    }
                    layer_json.insert("section".into(), Value::Object(section));
                }
                if let Some(dp) = layer.disable_plugin {
                    let pname = PLUGIN_NAMES[dp];
                    cfg_toml.push_str(&format!("[plugins.{pname}]\nenabled = false\n"));
                    layer_json.insert("plugins".into(), json!({ pname: { "enabled": false } }));
                }
                if layer.nested_stack {
                    cfg_toml.push_str("[[stack]]\nlabel = \"evil\"\n");
                    expected_nested_diags += 1;
                }
                if !cfg_toml.is_empty() {
                    fs::write(ldir.join("config.toml"), cfg_toml).unwrap();
                    merge_config_leaf_keys(&mut expected_cfg, &Value::Object(layer_json));
                }

                for (pidx, pspec) in layer.plugins.iter().enumerate() {
                    let pname = PLUGIN_NAMES[pidx];
                    match pspec {
                        PluginLayerSpec::Absent => {}
                        PluginLayerSpec::DeclarativeSkill => {
                            let pdir = ldir.join("plugins").join(pname);
                            fs::create_dir_all(&pdir).unwrap();
                            fs::write(pdir.join("SKILL.md"), "# skill\n").unwrap();
                            expected_providers
                                .entry(pname.into())
                                .or_default()
                                .push((label.clone(), None));
                        }
                        PluginLayerSpec::Manifest { cmd, policies, caps } => {
                            let pdir = ldir.join("plugins").join(pname);
                            fs::create_dir_all(&pdir).unwrap();
                            let mut m = format!("name = \"{pname}\"\n");
                            if let Some(c) = cmd {
                                m.push_str(&format!("cmd = [\"{c}\"]\n"));
                            }
                            for &(gidx, level) in policies {
                                let gname = POLICY_GROUPS[gidx];
                                m.push_str(&format!(
                                    "\n[[groups]]\nname = \"{gname}\"\nkind = \"policy\"\nlevel = {level}\n"
                                ));
                                expected_pinned
                                    .entry((pname.into(), gname.into()))
                                    .or_insert_with(|| (label.clone(), level));
                            }
                            for &cidx in caps {
                                let cname = CAP_GROUPS[cidx];
                                m.push_str(&format!(
                                    "\n[[groups]]\nname = \"{cname}\"\nkind = \"capability\"\n"
                                ));
                            }
                            fs::write(pdir.join("plugin.toml"), m).unwrap();
                            expected_providers
                                .entry(pname.into())
                                .or_default()
                                .push((label.clone(), cmd.as_ref().map(|c| vec![c.clone()])));
                        }
                    }
                }

                entries.push(StackEntry {
                    label,
                    path: Some(ldir),
                    base_rev: None,
                    embedded: false,
                });
            }

            let resolved = resolve_stack(&entries, &embedded).unwrap();
            prop_assert_eq!(&resolved.config, &expected_cfg);
            prop_assert!(resolved.config.get("stack").is_none());
            let nested_diags = resolved
                .diagnostics
                .iter()
                .filter(|d| d.message.contains("stack"))
                .count();
            prop_assert_eq!(nested_diags, expected_nested_diags);

            // Every lower-layer pinned policy group survives shadowing with its lowest-layer payload.
            let mut got_pinned: BTreeMap<(String, String), (String, u8)> = BTreeMap::new();
            for pg in &resolved.pinned_policies {
                let level = pg.raw_group.get("level").and_then(Value::as_u64).unwrap() as u8;
                let dup = got_pinned.insert(
                    (pg.plugin.clone(), pg.group.clone()),
                    (pg.label.clone(), level),
                );
                prop_assert!(dup.is_none(), "duplicate pinned policy group: {:?}", pg);
                prop_assert!(is_pinned_policy_group(&resolved, &pg.group));
            }
            prop_assert_eq!(&got_pinned, &expected_pinned);

            for cap in CAP_GROUPS {
                prop_assert!(!is_pinned_policy_group(&resolved, cap));
            }

            // Provenance matches bottom-to-top provider chain.
            prop_assert_eq!(resolved.plugins.len(), expected_providers.len());
            for (pname, chain) in &expected_providers {
                let unit = &resolved.plugins[pname];
                let (win_label, win_cmd) = chain.last().unwrap();
                let shadowed: Vec<String> =
                    chain[..chain.len() - 1].iter().map(|(l, _)| l.clone()).collect();
                prop_assert_eq!(&unit.provenance.winning_label, win_label);
                prop_assert_eq!(&unit.provenance.shadowed_labels, &shadowed);
                if chain.len() >= 2 {
                    let (_, prev_cmd) = &chain[chain.len() - 2];
                    let want_override = match (win_cmd, prev_cmd) {
                        (Some(n), Some(p)) => n != p,
                        (Some(_), None) => true,
                        (None, _) => false,
                    };
                    prop_assert_eq!(unit.provenance.cmd_overridden, want_override);
                }
                let unit_groups: BTreeSet<&str> =
                    unit.pinned_policies.iter().map(|g| g.group.as_str()).collect();
                let want_groups: BTreeSet<&str> = expected_pinned
                    .keys()
                    .filter(|(p, _)| p == pname)
                    .map(|(_, g)| g.as_str())
                    .collect();
                prop_assert_eq!(unit_groups, want_groups);
            }

            // Mutation policy guards: unprivileged cannot alter [[stack]] or any pinned policy.
            let stack_req = PolicyMutationRequest {
                privileged_operator: false,
                modifies_stack: true,
                disabled_groups: &[],
                modified_config_keys: &[],
                spawned_cmd_plugins: &[],
            };
            prop_assert!(enforce_stack_mutation_policy(&resolved, &stack_req).is_err());
            let priv_stack_req = PolicyMutationRequest { privileged_operator: true, ..stack_req };
            prop_assert!(enforce_stack_mutation_policy(&resolved, &priv_stack_req).is_ok());

            let lower = json!({});
            let stack_cand = json!({"stack": [{"label": "x"}]});
            prop_assert!(
                validate_pinned_policies_unmodified(&resolved, &lower, &stack_cand, false)
                    .is_err()
            );

            for (pname, gname) in expected_pinned.keys() {
                for target in [gname.clone(), pname.clone()] {
                    let dis = [target];
                    let req = PolicyMutationRequest {
                        privileged_operator: false,
                        modifies_stack: false,
                        disabled_groups: &dis,
                        modified_config_keys: &[],
                        spawned_cmd_plugins: &[],
                    };
                    prop_assert!(enforce_stack_mutation_policy(&resolved, &req).is_err());
                    let priv_req = PolicyMutationRequest { privileged_operator: true, ..req };
                    prop_assert!(enforce_stack_mutation_policy(&resolved, &priv_req).is_ok());
                }
                for forbidden in [
                    json!({"plugins": {"disabled": [gname]}}),
                    json!({"plugins": {"disabled": [pname]}}),
                    json!({"plugins": {pname: {"enabled": false}}}),
                    json!({pname: {"enabled": false}}),
                    json!({gname: {"level": 99}}),
                    json!({"plugins": {gname: {"level": 99}}}),
                    json!({"plugins": {pname: {"groups": {gname: {"level": 99}}}}}),
                ] {
                    prop_assert!(
                        validate_pinned_policies_unmodified(&resolved, &lower, &forbidden, false)
                            .is_err(),
                        "expected unprivileged rejection for {}",
                        forbidden
                    );
                    prop_assert!(validate_pinned_policies_unmodified(
                        &resolved, &lower, &forbidden, true
                    )
                    .is_ok());
                }
                let benign = json!({"plugins": {pname: {"theme": "compact"}}});
                prop_assert!(
                    validate_pinned_policies_unmodified(&resolved, &lower, &benign, false).is_ok()
                );
            }
            Ok(())
        },
    );
}

fn arb_door() -> impl Strategy<Value = DoorClass> {
    prop_oneof![Just(DoorClass::Read), Just(DoorClass::TwoWay), Just(DoorClass::OneWay)]
}

fn arb_tool_pattern() -> impl Strategy<Value = String> {
    prop_oneof![
        Just("read_file".to_string()),
        Just("edit_file".to_string()),
        Just("run_shell_command".to_string()),
        Just("store_*".to_string()),
        Just("*_file".to_string()),
    ]
}

fn arb_role_policy_cfg() -> impl Strategy<Value = (bool, RoleToolPolicyConfig)> {
    (
        any::<bool>(),
        prop::option::of(arb_door()),
        prop::collection::vec(arb_tool_pattern(), 0..=3),
        prop::collection::vec(arb_tool_pattern(), 0..=2),
        prop::collection::vec(arb_tool_pattern(), 0..=2),
        prop::option::of(any::<bool>()),
        prop::option::of(any::<bool>()),
    )
        .prop_map(|(enabled, max_door, allow, deny, one_way_allow, req_confirm, respect_skills)| {
            (
                enabled,
                RoleToolPolicyConfig {
                    max_door,
                    allow,
                    deny,
                    one_way_allow,
                    require_one_way_confirmation: req_confirm,
                    respect_skills,
                    ..Default::default()
                },
            )
        })
}

fn build_policy(enabled: bool, cfg: &RoleToolPolicyConfig) -> ToolPolicy {
    let mut p = ToolPolicy::from_role_config(cfg);
    p.enabled = enabled;
    p
}

#[test]
fn services_prop_tool_policy_clamp_and_door_monotonicity() {
    let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
    run_seeded(
        "services_prop_tool_policy_clamp_and_door_monotonicity",
        SEED_POLICY,
        192,
        (
            arb_role_policy_cfg(),
            arb_role_policy_cfg(),
            any::<bool>(),
            0usize..TOOL_NAMES.len(),
            arb_door(),
        ),
        |((e1, c1), (e2, c2), tainted, tidx, door)| {
            let p1 = build_policy(e1, &c1);
            let p2 = build_policy(e2, &c2);
            let clamped = p1.clamp_with(&p2);
            let self_clamped = p1.clamp_with(&p1);

            let state = TurnState { tainted, ..Default::default() };
            let tc = ToolCall {
                id: "call-1".into(),
                name: TOOL_NAMES[tidx].into(),
                args: json!({}),
                signature: None,
            };

            let r1 = p1.check_call(&state, &tc).is_ok();
            let r2 = p2.check_call(&state, &tc).is_ok();
            let rc = clamped.check_call(&state, &tc).is_ok();
            let rs = self_clamped.check_call(&state, &tc).is_ok();
            if !r1 || !r2 {
                prop_assert!(!rc, "clamp_with loosened check_call for {}", tc.name);
            }
            prop_assert_eq!(rs, r1, "clamp_with not idempotent on check_call");

            let d1 = rt.block_on(p1.check_call_with_door(&state, &tc, door)).is_ok();
            let d2 = rt.block_on(p2.check_call_with_door(&state, &tc, door)).is_ok();
            let dc = rt.block_on(clamped.check_call_with_door(&state, &tc, door)).is_ok();
            let ds = rt.block_on(self_clamped.check_call_with_door(&state, &tc, door)).is_ok();
            if !d1 || !d2 {
                prop_assert!(
                    !dc,
                    "clamp_with loosened check_call_with_door for {} ({:?})",
                    tc.name,
                    door
                );
            }
            prop_assert_eq!(ds, d1, "clamp_with not idempotent on check_call_with_door");

            if p1.enabled && tainted && door != DoorClass::Read && tc.name != "return_output" {
                prop_assert!(!d1, "tainted turn permitted non-read tool {}", tc.name);
            }
            if let Some(m1) = p1.max_door {
                prop_assert!(clamped.max_door.is_some_and(|mc| mc <= m1));
            }
            if let Some(m2) = p2.max_door {
                prop_assert!(clamped.max_door.is_some_and(|mc| mc <= m2));
            }
            prop_assert_eq!(parse_door_class_strict(door.as_str()).unwrap(), door);
            prop_assert_eq!(
                parse_door_class_strict(&door.as_str().to_ascii_uppercase()).unwrap(),
                door
            );
            Ok(())
        },
    );

    // Custom/unknown roles without explicit config always fail closed regardless of defaults flag.
    run_seeded(
        "services_prop_custom_role_fails_closed",
        SEED_POLICY ^ 0xFF,
        64,
        ("[a-z][a-z0-9_-]{0,12}", any::<bool>(), arb_door()),
        |(role, apply_defaults, door)| {
            prop_assume!(!RoleToolPolicyConfig::is_standard_role(&role));
            let pol = ToolPolicy::resolve_for_role(Some(&role), None, apply_defaults);
            prop_assert_eq!(pol.max_door, Some(DoorClass::Read));
            let state = TurnState::default();
            let shell = ToolCall {
                id: "s".into(),
                name: "run_shell_command".into(),
                args: json!({}),
                signature: None,
            };
            prop_assert!(rt.block_on(pol.check_call_with_door(&state, &shell, door)).is_err());
            if door != DoorClass::Read {
                let edit = ToolCall {
                    id: "e".into(),
                    name: "edit_file".into(),
                    args: json!({}),
                    signature: None,
                };
                prop_assert!(rt.block_on(pol.check_call_with_door(&state, &edit, door)).is_err());
            }
            Ok(())
        },
    );
}
