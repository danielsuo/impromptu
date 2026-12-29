//! Deterministic property-based tests (`proptest`) exercising multi-layer `[[stack]]`
//! `[tool_policy]` leaf-key merging (including nested `[[stack]]` stripping, missing/embedded
//! layer tolerance, duplicate/invalid label rejection, and monotonic `[agents.<id>]` narrowing)
//! and `impromptu_services::ToolPolicy` + `DoorClass` monotonic composition.

use impromptu_services::policy::{
    load_role_tool_policy, parse_door_class_strict, RoleToolPolicyConfig, ToolPolicy,
};
use impromptu_core::agent::{ToolCall, TurnState};
use impromptu_core::tool::DoorClass;
use proptest::prelude::*;
use proptest::test_runner::{Config, RngAlgorithm, RngSeed, TestRunner};
use serde_json::json;
use std::fs;

const SEED_STACK: u64 = 0x5E20_0002_2026_1222;
const SEED_POLICY: u64 = 0x5E20_0003_2026_1222;

const TOOL_NAMES: [&str; 5] = [
    "read_file",
    "edit_file",
    "run_shell_command",
    "store_reply",
    "return_output",
];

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

#[derive(Debug, Clone)]
struct StackPolicyLayerSpec {
    missing_dir: bool,
    nested_stack: bool,
    max_door: Option<DoorClass>,
    deny: Option<Vec<String>>,
    allow: Option<Vec<String>>,
    require_confirm: Option<bool>,
    respect_skills: Option<bool>,
}

fn arb_stack_policy_layer() -> impl Strategy<Value = StackPolicyLayerSpec> {
    (
        any::<bool>(),
        any::<bool>(),
        prop::option::of(arb_door()),
        prop::option::of(prop::collection::vec(arb_tool_pattern(), 0..=2)),
        prop::option::of(prop::collection::vec(arb_tool_pattern(), 0..=3)),
        prop::option::of(any::<bool>()),
        prop::option::of(any::<bool>()),
    )
        .prop_map(
            |(missing_dir, nested_stack, max_door, deny, allow, require_confirm, respect_skills)| {
                StackPolicyLayerSpec {
                    missing_dir,
                    nested_stack,
                    max_door,
                    deny,
                    allow,
                    require_confirm,
                    respect_skills,
                }
            },
        )
}

#[test]
fn services_prop_stack_tool_policy_merge_and_agent_narrowing() {
    run_seeded(
        "services_prop_stack_tool_policy_merge_and_agent_narrowing",
        SEED_STACK,
        96,
        (
            any::<bool>(),
            prop::collection::vec(arb_stack_policy_layer(), 1..=4),
            prop::option::of(arb_door()),
        ),
        |(with_embedded, layers, agent_door)| {
            let tmp = tempfile::tempdir().unwrap();
            let mut stack_entries = Vec::new();
            if with_embedded {
                stack_entries.push(json!({ "label": "base", "embedded": true }));
            }

            let mut any_tp = false;
            let mut exp_door: Option<DoorClass> = None;
            let mut exp_deny: Vec<String> = Vec::new();
            let mut exp_allow: Vec<String> = Vec::new();
            let mut exp_confirm: Option<bool> = None;
            let mut exp_skills: Option<bool> = None;

            for (idx, layer) in layers.iter().enumerate() {
                let label = format!("layer-{idx}");
                let ldir = tmp.path().join(&label);
                stack_entries.push(json!({
                    "label": label,
                    "path": ldir.to_string_lossy().to_string(),
                }));
                if layer.missing_dir {
                    continue;
                }
                fs::create_dir_all(&ldir).unwrap();

                let mut toml_body = String::new();
                if layer.nested_stack {
                    toml_body.push_str(
                        "[[stack]]\nlabel = \"nested-ignored\"\npath = \"/nope\"\n\n",
                    );
                }
                let has_tp = layer.max_door.is_some()
                    || layer.deny.is_some()
                    || layer.allow.is_some()
                    || layer.require_confirm.is_some()
                    || layer.respect_skills.is_some();
                if has_tp {
                    any_tp = true;
                    toml_body.push_str("[tool_policy]\n");
                    if let Some(d) = layer.max_door {
                        toml_body.push_str(&format!("max_door = \"{}\"\n", d.as_str()));
                        exp_door = Some(d);
                    }
                    if let Some(ref deny) = layer.deny {
                        toml_body.push_str(&format!("deny = {deny:?}\n"));
                        exp_deny = deny.clone();
                    }
                    if let Some(ref allow) = layer.allow {
                        toml_body.push_str(&format!("allow = {allow:?}\n"));
                        exp_allow = allow.clone();
                    }
                    if let Some(rc) = layer.require_confirm {
                        toml_body.push_str(&format!("require_one_way_confirmation = {rc}\n"));
                        exp_confirm = Some(rc);
                    }
                    if let Some(rs) = layer.respect_skills {
                        toml_body.push_str(&format!("respect_skills = {rs}\n"));
                        exp_skills = Some(rs);
                    }
                }
                if !toml_body.is_empty() {
                    fs::write(ldir.join("config.toml"), toml_body).unwrap();
                }
            }

            let cfg_path = tmp.path().join("config.toml");
            let root = json!({
                "stack": stack_entries,
                "agents": { "worker": {} },
            });
            let resolved = load_role_tool_policy(&root, &cfg_path, Some("worker")).unwrap();
            if !any_tp {
                prop_assert!(resolved.is_none());
            } else {
                let got = resolved.unwrap();
                prop_assert_eq!(got.max_door, exp_door);
                prop_assert_eq!(&got.deny, &exp_deny);
                prop_assert_eq!(&got.allow, &exp_allow);
                prop_assert_eq!(got.require_one_way_confirmation, exp_confirm);
                prop_assert_eq!(got.respect_skills, exp_skills);
            }

            // Agent-level `max_door` narrows monotonically over merged stack `[tool_policy]` and
            // fails closed when attempting to widen past the stack ceiling.
            if let Some(ad) = agent_door {
                let root_with_agent = json!({
                    "stack": root["stack"],
                    "agents": {
                        "worker": {
                            "tool_policy": { "max_door": ad.as_str() }
                        }
                    },
                });
                let res = load_role_tool_policy(&root_with_agent, &cfg_path, Some("worker"));
                match exp_door {
                    Some(sd) if ad > sd => {
                        prop_assert!(res.is_err(), "widening {sd:?} -> {ad:?} must fail closed");
                    }
                    _ => {
                        let got = res.unwrap().unwrap();
                        prop_assert_eq!(got.max_door, Some(ad));
                    }
                }
            }
            Ok(())
        },
    );

    // Duplicate and invalid [[stack]] labels always fail closed.
    let tmp = tempfile::tempdir().unwrap();
    let cfg_path = tmp.path().join("config.toml");
    for bad_stack in [
        json!([{"label": "dup"}, {"label": "dup"}]),
        json!([{"label": "UpperCase"}]),
        json!([{"label": "-leading-dash"}]),
        json!([{"label": ""}]),
    ] {
        let root = json!({ "stack": bad_stack, "agents": { "worker": {} } });
        assert!(load_role_tool_policy(&root, &cfg_path, Some("worker")).is_err());
    }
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
