use super::*;
use std::process::Command;

fn run_node_if_present(files: &[(&str, &str)], check_js: &str) {
    let Some(node) = std::env::var_os("NODE_BIN") else {
        return;
    };
    let dir = tempfile::tempdir().expect("tempdir");
    for (rel, body) in files {
        let p = dir.path().join(rel);
        if let Some(parent) = p.parent() {
            std::fs::create_dir_all(parent).expect("mkdir");
        }
        std::fs::write(&p, body).expect("write");
    }
    let runner = dir.path().join("__check.mjs");
    std::fs::write(&runner, check_js).expect("write runner");
    let out = Command::new(node)
        .arg("--no-warnings")
        .arg(&runner)
        .output()
        .expect("spawn node");
    assert!(
        out.status.success(),
        "node check failed (status={}):\nstdout:\n{}\nstderr:\n{}",
        out.status,
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

fn pack_map(
    raw_sha: &str,
    map: &BTreeMap<&str, &str>,
) -> Result<Option<PackedPluginPlan>, BundleError> {
    let owned: BTreeMap<String, &str> = map.iter().map(|(k, v)| ((*k).to_string(), *v)).collect();
    pack_plugin_chunks(raw_sha, &owned)
}

#[test]
fn packs_lexical_traps_reexports_defaults_collisions_and_live_bindings() {
    let mut dist = BTreeMap::new();
    dist.insert(
        "ui/dist/a.js",
        r#"
// import { Fake } from './missing.js';
/* export * from './also_missing.js'; */
const shared = 'from-a';
const re1 = /import\s+['"]\/[a-z/]+['"]/g;
const re2 = (10 / 2) + (true ? /a\/b/.source.length : 0);
const tpl = `export default ${/x\/y/.test('x/y') ? 'ok' : `nested ${shared}`}`;
const str = "import './nope.js'; export const Z = 1;";
const num = 0x1e + 1_000;
export let count = 1;
export function inc() {
    count += 2;
    const prev = count++;
    ++count;
    return prev;
}
export function setCount(n) { count = n; }
export const [FIRST, SECOND] = [shared, re2];
export const MULTI_A = 7, MULTI_B = num;
export function info() { return { shared, re1: re1.source, tpl, str, metaUrl: import.meta.url }; }
export default function () { return 'default-a'; }
"#,
    );
    dist.insert(
        "ui/dist/b.js",
        r#"
import defA, { count as v, inc, info } from './a.js';
import * as nsA from './a.js';
const shared = 'from-b';
globalThis.__order.push('b');
export function readLive() {
    return { v, nsCount: nsA.count, def: defA(), shared, aShared: info().shared };
}
export function bump() { return inc(); }
export * from './a.js';
export * as aNs from './a.js';
"#,
    );
    dist.insert(
        "ui/dist/sub/c.js",
        r#"
import { readLive } from '../b.js';
globalThis.__order.push('c');
export const subMeta = () => ({
    url: import.meta.url,
    resolved: import.meta.resolve('../a.js'),
});
export const loadA = () => import('../a.js');
export { readLive as readFromC };
export default class { tag() { return 'cls-c'; } }
"#,
    );
    dist.insert(
        "ui/dist/index.js",
        r#"
import ClsC, { readFromC, subMeta, loadA } from './sub/c.js';
import { bump, count, setCount, aNs } from './b.js';
globalThis.__order.push('index');
export { bump, count, setCount, readFromC, subMeta, loadA, aNs, ClsC };
export { FIRST, SECOND, MULTI_A, MULTI_B } from './b.js';
export default 42;
"#,
    );

    let p1 = pack_map("0123456789abcdef", &dist)
        .expect("pack ok")
        .expect("packed");
    let p2 = pack_map("0123456789abcdef", &dist)
        .expect("pack ok 2")
        .expect("packed 2");
    assert_eq!(p1.packed_sha16, p2.packed_sha16, "deterministic hash");
    assert_ne!(p1.packed_sha16, "0123456789abcdef");
    let idx = &p1.chunks["ui/dist/index.js"];
    assert_eq!(idx.bytes, p2.chunks["ui/dist/index.js"].bytes);
    assert_eq!(idx.members.len(), 4);
    assert!(idx.external_imports.is_empty());
    assert!(idx.mutable_exports.contains("count"));
    assert!(idx.exports.contains(&"default".to_string()));
    assert!(idx.exports.contains(&"aNs".to_string()));
    let code = std::str::from_utf8(&idx.bytes).expect("utf8");
    assert!(!code.contains("also_missing.js"), "comments must be stripped");
    assert!(code.contains("Promise.resolve("), "internal dynamic import rewritten");
    assert!(code.contains("0x1e+1_000") || code.contains("0x1e + 1_000"));

    run_node_if_present(
        &[
            ("package.json", r#"{"type":"module"}"#),
            ("ui/dist/index.js", code),
        ],
        r#"
import assert from 'node:assert/strict';
globalThis.__order = [];
const m = await import('./ui/dist/index.js');
assert.deepEqual(globalThis.__order, ['b', 'c', 'index']);
assert.equal(m.default, 42);
assert.equal(m.FIRST, 'from-a');
assert.equal(m.SECOND, 9);
assert.equal(m.MULTI_A, 7);
assert.equal(m.MULTI_B, 1030);
assert.equal(m.count, 1);
assert.equal(m.readFromC().v, 1);
assert.equal(m.readFromC().def, 'default-a');
assert.equal(m.readFromC().shared, 'from-b');
assert.equal(m.readFromC().aShared, 'from-a');
const prev = m.bump();
assert.equal(prev, 3);
assert.equal(m.count, 5);
assert.equal(m.readFromC().v, 5);
assert.equal(m.readFromC().nsCount, 5);
assert.equal(m.aNs.count, 5);
m.setCount(99);
assert.equal(m.count, 99);
assert.equal(m.readFromC().v, 99);
const dynA = await m.loadA();
assert.equal(dynA.count, 99);
assert.equal(dynA[Symbol.toStringTag], 'Module');
assert.equal(new m.ClsC().tag(), 'cls-c');
assert.ok(m.subMeta().url.endsWith('/ui/dist/sub/c.js'), m.subMeta().url);
assert.ok(m.subMeta().resolved.endsWith('/ui/dist/a.js'), m.subMeta().resolved);
"#,
    );
}

#[test]
fn packs_cyclic_deferred_imports_and_lazy_shared_eager_module_once() {
    let mut dist = BTreeMap::new();
    dist.insert(
        "ui/dist/shared.js",
        r#"
globalThis.__sharedEvals = (globalThis.__sharedEvals || 0) + 1;
export const token = { id: 'singleton' };
export let state = 'init';
export function setState(s) { state = s; }
export const hidden = 'only-for-lazy';
"#,
    );
    dist.insert(
        "ui/dist/cycle_a.js",
        r#"
import { fromB } from './cycle_b.js';
export const A_VAL = 10;
export function callB() { return fromB() + 1; }
"#,
    );
    dist.insert(
        "ui/dist/cycle_b.js",
        r#"
import { A_VAL } from './cycle_a.js';
export function fromB() { return A_VAL * 2; }
"#,
    );
    dist.insert(
        "ui/dist/index.js",
        r#"
import { token, setState } from './shared.js';
import { callB } from './cycle_a.js';
export { token, setState, callB };
export const loadLazy = () => import('./lazy_settings.js');
"#,
    );
    dist.insert(
        "ui/dist/boot.js",
        r#"
import { callB } from './index.js';
globalThis.__booted = (globalThis.__booted || 0) + 1;
globalThis.__bootVal = callB();
"#,
    );
    dist.insert(
        "ui/dist/lazy_settings.js",
        r#"
import { token, state, hidden } from './shared.js';
globalThis.__lazyEvals = (globalThis.__lazyEvals || 0) + 1;
export function inspect() { return { token, state, hidden }; }
"#,
    );

    let plan = pack_map("abcdef0123456789", &dist)
        .expect("pack ok")
        .expect("packed");
    assert!(!plan.inlined.contains("ui/dist/lazy_settings.js"));
    assert!(plan.chunks.contains_key("ui/dist/boot.js"));
    assert!(plan.chunks.contains_key("ui/dist/index.js"));
    assert!(plan.chunks.contains_key("ui/dist/lazy_settings.js"));
    let boot_js = std::str::from_utf8(&plan.chunks["ui/dist/boot.js"].bytes).expect("utf8");
    let idx_js = std::str::from_utf8(&plan.chunks["ui/dist/index.js"].bytes).expect("utf8");
    let lazy_js =
        std::str::from_utf8(&plan.chunks["ui/dist/lazy_settings.js"].bytes).expect("utf8");
    assert!(!boot_js.contains("__lazyEvals"), "lazy module stayed out of eager boot chunk");
    assert!(idx_js.contains("from'./boot.js'"), "index shim re-exports boot chunk");
    assert!(!idx_js.contains("__imp_s_"), "index shim keeps exact index exports");
    assert!(lazy_js.contains("from'./boot.js'"), "lazy module imports shared eager from boot");

    run_node_if_present(
        &[
            ("package.json", r#"{"type":"module"}"#),
            ("ui/dist/boot.js", boot_js),
            ("ui/dist/index.js", idx_js),
            ("ui/dist/lazy_settings.js", lazy_js),
        ],
        r#"
import assert from 'node:assert/strict';
await import('./ui/dist/boot.js');
assert.equal(globalThis.__booted, 1);
assert.equal(globalThis.__bootVal, 21);
assert.equal(globalThis.__sharedEvals, 1);
assert.equal(globalThis.__lazyEvals, undefined);
const idx = await import('./ui/dist/index.js');
assert.equal(globalThis.__booted, 1);
assert.equal(globalThis.__sharedEvals, 1);
assert.deepEqual(Object.keys(idx).sort(), ['callB', 'loadLazy', 'setState', 'token']);
const lazy = await idx.loadLazy();
assert.equal(globalThis.__lazyEvals, 1);
assert.equal(globalThis.__sharedEvals, 1);
assert.equal(lazy.inspect().token, idx.token);
assert.equal(lazy.inspect().hidden, 'only-for-lazy');
assert.equal(lazy.inspect().state, 'init');
idx.setState('updated');
assert.equal(lazy.inspect().state, 'updated');
"#,
    );
}

#[test]
fn skips_single_file_eager_plugin_with_lazy_only_siblings() {
    let mut dist = BTreeMap::new();
    dist.insert(
        "ui/dist/index.js",
        "export const open = () => import('./panel.js');\n",
    );
    dist.insert("ui/dist/panel.js", "export const ok = true;\n");
    assert!(pack_map("0123456789abcdef", &dist)
        .expect("ok")
        .is_none());
}

#[test]
fn fails_closed_on_unsupported_syntax_and_eager_cycle_reads() {
    let cases = [
        ("tla", "export const x = await Promise.resolve(1);\n"),
        ("tla_block", "if (true) { await Promise.resolve(1); }\n"),
        ("direct_eval", "export const x = eval('1 + 1');\n"),
        ("with_stmt", "with (obj) { x(); }\n"),
        ("import_attr", "import d from './x.json' with { type: 'json' };\n"),
        ("dyn_opts", "export const f = () => import('./x.json', { with: { type: 'json' } });\n"),
        ("string_export", "const a = 1; export { a as 'bad-name' };\n"),
        ("unterminated_str", "export const x = 'oops\n"),
        ("unclosed_brace", "export function f() {\n"),
        ("regex_v", "export const r = /[a]/v;\n"),
        ("hashbang", "#!/usr/bin/env node\nexport const x = 1;\n"),
        ("shadowed_mut", "export let x = 1; export function f(x) { x = 2; return x; }\n"),
        ("destruct_mut", "export let x = 1; export function f() { [x] = [2]; }\n"),
        ("for_mut", "export let x = 1; export function f(a) { for (x of a) {} }\n"),
        ("top_return", "return 1;\n"),
    ];
    for (label, bad_src) in cases {
        let mut dist = BTreeMap::new();
        dist.insert(
            "ui/dist/index.js",
            "export * from './bad.js'; export const ok = 1;\n",
        );
        dist.insert("ui/dist/bad.js", bad_src);
        assert!(
            pack_map("0123456789abcdef", &dist).is_err(),
            "expected fail-closed error for {label}"
        );
    }

    // Eager top-level read across a cycle fails closed rather than observing undefined.
    let mut cyc = BTreeMap::new();
    cyc.insert(
        "ui/dist/index.js",
        "import { b } from './b.js'; export const a = 1; export { b };\n",
    );
    cyc.insert(
        "ui/dist/b.js",
        "import { a } from './index.js'; export const b = a + 1;\n",
    );
    assert!(pack_map("0123456789abcdef", &cyc).is_err());

    // UI packer isolates a single unsupported module as standalone while packing healthy peers.
    let mut ui = BTreeMap::new();
    ui.insert("ui/core/a.js".into(), "export const a = 1;\n".into());
    ui.insert("ui/core/b.js".into(), "import { a } from './a.js'; export const b = a + 1;\n".into());
    ui.insert("ui/core/bad.js".into(), "export const z = await Promise.resolve(3);\n".into());
    let plan = pack_ui_chunks(&ui, &UiPackOptions::default(), &BTreeSet::new());
    assert_eq!(plan.chunks.len(), 1);
    assert!(plan.module_map.contains_key("ui/core/a.js"));
    assert!(plan.module_map.contains_key("ui/core/b.js"));
    assert!(!plan.module_map.contains_key("ui/core/bad.js"));
    assert_eq!(plan.fallbacks.len(), 1);
}

#[test]
fn packs_all_workspace_plugin_ui_dirs_when_present() {
    let Some(root) = std::env::var_os("IMP_ESM_TEST_REPO_ROOT") else {
        return;
    };
    let root = std::path::PathBuf::from(root);
    let plugins_dir = root.join("packages");
    let mut entries: Vec<(String, std::path::PathBuf)> = std::fs::read_dir(&plugins_dir)
        .expect("read plugins")
        .flatten()
        .map(|e| (e.file_name().to_string_lossy().to_string(), e.path()))
        .collect();
    let agent_dir = root.join("agent");
    if agent_dir.is_dir() {
        entries.push(("agents".to_string(), agent_dir));
    }
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    let dump_dir = std::env::var_os("IMP_ESM_DUMP_DIR").map(std::path::PathBuf::from);
    if let Some(ref d) = dump_dir {
        let m = crate::asset_pack::embedded_asset_manifest();
        let bundle = crate::asset_pack::embedded_ui_assets_bundle();
        let mut sources = BTreeMap::new();
        let mut keys = BTreeSet::new();
        for k in m.assets.keys() {
            if k.ends_with(".js") || k.ends_with(".mjs") {
                keys.insert(k.clone());
                let b = (bundle.lookup_asset)(k).expect("embedded");
                sources.insert(k.clone(), String::from_utf8(b.to_vec()).expect("utf8"));
            }
        }
        let plan = pack_ui_chunks(
            &sources,
            &UiPackOptions {
                lazy_js: crate::asset_pack::LAZY_UI_JS,
                extra_js: crate::asset_pack::EXTRA_UI_JS,
                has_extra_css: true,
            },
            &keys,
        );
        assert!(plan.fallbacks.is_empty(), "UI fallbacks: {:?}", plan.fallbacks);
        for (lp, ch) in &plan.chunks {
            let p = d.join(lp);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(&p, &ch.bytes).unwrap();
            println!("UI chunk {lp}: members={} raw={}B exports={}", ch.members.len(), ch.bytes.len(), ch.exports.len());
        }
        std::fs::write(
            d.join("ui_map.json"),
            serde_json::to_string_pretty(&plan.module_map).unwrap(),
        )
        .unwrap();
    }
    for (name, pdir) in entries {
        let dist_dir = pdir.join("ui/dist");
        if !dist_dir.is_dir() {
            continue;
        }
        let mut owned = BTreeMap::new();
        for f in std::fs::read_dir(&dist_dir).expect("read dist").flatten() {
            let fnm = f.file_name().to_string_lossy().to_string();
            if fnm.ends_with(".js") || fnm.ends_with(".mjs") {
                owned.insert(
                    format!("ui/dist/{fnm}"),
                    std::fs::read_to_string(f.path()).expect("read js"),
                );
            }
        }
        if owned.is_empty() {
            continue;
        }
        let refs: BTreeMap<String, &str> =
            owned.iter().map(|(k, v)| (k.clone(), v.as_str())).collect();
        let res = pack_plugin_chunks("0123456789abcdef", &refs)
            .unwrap_or_else(|e| panic!("plugin {name} failed to pack: {e}"));
        match res {
            Some(plan) => {
                println!(
                    "plugin {name}: packed_sha16={} inlined={}/{} chunks={:?}",
                    plan.packed_sha16,
                    plan.inlined.len(),
                    owned.len(),
                    plan.chunks
                        .iter()
                        .map(|(k, c)| (k.as_str(), c.bytes.len(), c.exports.len()))
                        .collect::<Vec<_>>()
                );
                if let Some(ref d) = dump_dir {
                    for (rel, ch) in &plan.chunks {
                        let p = d.join("plugins").join(&name).join(rel);
                        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
                        std::fs::write(&p, &ch.bytes).unwrap();
                    }
                }
            }
            None => println!("plugin {name}: standalone (eager < 2 of {})", owned.len()),
        }
    }
}

fn decode_vlq_mappings(mappings: &str) -> Vec<SourceMapSegment> {
    const ALPHA: &[u8; 64] =
        b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = Vec::new();
    let mut src_idx = 0i64;
    let mut src_line = 0i64;
    let mut src_col = 0i64;
    for (gen_line, line) in mappings.split(';').enumerate() {
        if line.is_empty() {
            continue;
        }
        let mut gen_col = 0i64;
        for seg in line.split(',') {
            let bytes = seg.as_bytes();
            let mut i = 0usize;
            let mut vals = Vec::new();
            while i < bytes.len() {
                let mut vlq = 0u64;
                let mut shift = 0u32;
                loop {
                    let d = ALPHA.iter().position(|&c| c == bytes[i]).unwrap() as u64;
                    i += 1;
                    vlq |= (d & 0x1f) << shift;
                    shift += 5;
                    if (d & 0x20) == 0 {
                        break;
                    }
                }
                let neg = (vlq & 1) != 0;
                let mag = (vlq >> 1) as i64;
                vals.push(if neg { -mag } else { mag });
            }
            assert_eq!(vals.len(), 4, "expected 4-field VLQ segment in {seg:?}");
            gen_col += vals[0];
            src_idx += vals[1];
            src_line += vals[2];
            src_col += vals[3];
            out.push(SourceMapSegment {
                gen_line,
                gen_col: usize::try_from(gen_col).unwrap(),
                src_idx: usize::try_from(src_idx).unwrap(),
                src_line: usize::try_from(src_line).unwrap(),
                src_col: usize::try_from(src_col).unwrap(),
            });
        }
    }
    out
}

#[test]
fn sourcemap_v3_vlq_roundtrips_and_extra_reverse_dep_stays_in_shell() {
    let segs = vec![
        SourceMapSegment { gen_line: 0, gen_col: 0, src_idx: 0, src_line: 0, src_col: 0 },
        SourceMapSegment { gen_line: 0, gen_col: 42, src_idx: 0, src_line: 17, src_col: 4 },
        SourceMapSegment { gen_line: 3, gen_col: 2, src_idx: 2, src_line: 1, src_col: 0 },
        SourceMapSegment { gen_line: 3, gen_col: 1200, src_idx: 1, src_line: 500, src_col: 19 },
    ];
    let encoded = encode_sourcemap_mappings(&segs);
    assert_eq!(decode_vlq_mappings(&encoded), segs);
    let sources = vec!["a.js".to_string(), "b.js".to_string(), "c.js".to_string()];
    let raw1 = render_sourcemap_v3("bundle.js", &sources, &encoded);
    let raw2 = render_sourcemap_v3("bundle.js", &sources, &encoded);
    assert_eq!(raw1, raw2);
    let parsed: serde_json::Value = serde_json::from_slice(&raw1).unwrap();
    assert_eq!(parsed["version"], 3);
    assert_eq!(parsed["file"], "bundle.js");
    assert_eq!(parsed["mappings"], encoded);

    // If a shell component statically imports a module listed in `extra_js`,
    // `effective_extra` must promote it back into the shell chunk so shell never
    // depends on `@imp/components-extra`.
    let mut srcs = BTreeMap::new();
    srcs.insert("ui/components/shared.js".into(), "export const SHARED = 1;\n".into());
    srcs.insert(
        "ui/components/shell_btn.js".into(),
        "import { SHARED } from './shared.js';\nexport const BTN = SHARED + 1;\n".into(),
    );
    srcs.insert("ui/components/extra_a.js".into(), "export const EA = 10;\n".into());
    srcs.insert("ui/components/extra_b.js".into(), "export const EB = 20;\n".into());
    let existing: BTreeSet<String> = srcs.keys().cloned().collect();
    let plan = pack_ui_chunks(
        &srcs,
        &UiPackOptions {
            lazy_js: &[],
            extra_js: &[
                "ui/components/shared.js",
                "ui/components/extra_a.js",
                "ui/components/extra_b.js",
            ],
            has_extra_css: true,
        },
        &existing,
    );
    assert!(plan.fallbacks.is_empty(), "fallbacks: {:?}", plan.fallbacks);
    let shell_lp = plan.entry_aliases.get("@imp/components-shell").expect("shell alias");
    let extra_lp = plan.entry_aliases.get("@imp/components-extra").expect("extra alias");
    assert_eq!(plan.module_map.get("ui/components/shared.js"), Some(shell_lp));
    assert_eq!(plan.module_map.get("ui/components/shell_btn.js"), Some(shell_lp));
    assert_eq!(plan.module_map.get("ui/components/extra_a.js"), Some(extra_lp));
    assert_eq!(plan.module_map.get("ui/components/extra_b.js"), Some(extra_lp));
    let extra_code = std::str::from_utf8(&plan.chunks[extra_lp].bytes).unwrap();
    assert!(extra_code.contains("data-imp-ui-extra-bundle"));
    let loading_pos = extra_code
        .find("l.setAttribute('data-imp-css-state','loading')")
        .expect("extra CSS preamble must mark link loading for stylesheet recovery");
    let insert_pos = extra_code
        .find("b.parentNode.insertBefore(l,b.nextSibling)")
        .expect("extra CSS preamble must insert link after ui/bundle.css");
    assert!(
        loading_pos < insert_pos,
        "data-imp-css-state=loading must be set before DOM insertion"
    );
    assert!(extra_code.contains("l.dataset.impCssState=s"));
    let shell_code = std::str::from_utf8(&plan.chunks[shell_lp].bytes).unwrap();
    assert!(!shell_code.contains("data-imp-ui-extra-bundle"));
    assert!(!plan.chunks[shell_lp].external_imports.contains(extra_lp));
}
