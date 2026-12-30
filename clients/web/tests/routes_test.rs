//! `StaticUiHost` shell CSP, immutable asset headers, live Chrome CDP CSP gate (fail-closed
//! under `IMP_REQUIRE_CDP=1`), and `doctor.sh` #10g budget-gate precision tests.

use crate::common::{header_value, json, require_chrome_or_skip, run_cdp_python_script, StaticUi};

#[tokio::test]
async fn static_shell_csp_version_sw_and_immutable_asset_headers() {
    let u = StaticUi::start().await;
    let root = u.http("GET", "/", &[], None).await;
    assert_eq!(root.status, 200);
    let csp = header_value(&root.headers, "content-security-policy").expect("shell CSP");
    assert!(csp.contains("default-src 'self'"), "csp={csp}");
    assert!(csp.contains("object-src 'none'"), "csp={csp}");
    assert!(csp.contains("frame-ancestors 'none'"), "csp={csp}");

    let theme = u.http("GET", &format!("/assets/{}/ui/theme.css", u.hash), &[], None).await;
    assert_eq!(theme.status, 200);
    assert!(
        header_value(&theme.headers, "cache-control")
            .unwrap_or("")
            .contains("immutable"),
        "headers={}",
        theme.headers
    );
    let sw = u.http("GET", "/sw.js", &[], None).await;
    assert_eq!(sw.status, 200);
    assert_eq!(header_value(&sw.headers, "x-content-type-options"), Some("nosniff"));

    let ver = u.get_json("/api/version", 200).await;
    assert_eq!(ver["asset_manifest_hash"], json!(u.hash));
    assert_eq!(ver["ui_version"], json!(u.ui_version));
    u.end().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn m0b_v2_shell_live_chrome_cdp_csp_and_opaque_cors() {
    if !require_chrome_or_skip("m0b_v2_shell_live_chrome_cdp_csp_and_opaque_cors") {
        return;
    }
    let u = StaticUi::start().await;
    let base = format!("http://{}", u.addr);
    let py = r#"
import asyncio, json, os, subprocess, sys, tempfile, time, urllib.request, websockets
base = sys.argv[1]
chrome = os.environ["IMP_CHROME_BIN"]
with tempfile.TemporaryDirectory() as prof:
    proc = subprocess.Popen(
        [chrome, "--headless=new", "--no-sandbox", "--disable-gpu", "--disable-dev-shm-usage",
         "--remote-debugging-port=0", f"--user-data-dir={prof}", "about:blank"],
        stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
    )
    try:
        pf = os.path.join(prof, "DevToolsActivePort")
        dl = time.time() + 15
        while not os.path.isfile(pf) and time.time() < dl:
            time.sleep(0.05)
        port = open(pf).read().splitlines()[0].strip()
        tabs = json.loads(urllib.request.urlopen(f"http://127.0.0.1:{port}/json/list", timeout=5).read())
        ws_url = next(t["webSocketDebuggerUrl"] for t in tabs if t.get("type") == "page")
        async def main():
            async with websockets.connect(ws_url, max_size=4*1024*1024) as ws:
                seq = 0
                async def call(m, p=None):
                    nonlocal seq; seq += 1; cid = seq
                    await ws.send(json.dumps({"id": cid, "method": m, "params": p or {}}))
                    while True:
                        msg = json.loads(await asyncio.wait_for(ws.recv(), timeout=15))
                        if msg.get("id") == cid:
                            assert "error" not in msg, msg
                            return msg["result"]
                await call("Page.enable")
                await call("Page.navigate", {"url": base + "/"})
                await asyncio.sleep(0.3)
                res = await call("Runtime.evaluate", {
                    "returnByValue": True,
                    "expression": """(() => {
                        const root = document.getElementById('imp-root');
                        window.__xss = false;
                        const s = document.createElement('script');
                        s.textContent = 'window.__xss = true;';
                        document.head.appendChild(s);
                        return {hasRoot: !!root, xss: window.__xss, title: document.title};
                    })()"""
                })
                val = res["result"]["value"]
                assert val == {"hasRoot": True, "xss": False, "title": "Impromptu"}, val
        asyncio.run(main())
    finally:
        proc.terminate()
        try: proc.wait(timeout=5)
        except subprocess.TimeoutExpired: proc.kill()
"#;
    let out = run_cdp_python_script(py, &[&base]).await.expect("CDP output");
    assert!(
        out.status.success(),
        "shell CDP failed: stdout={} stderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    u.end().await;
}

#[test]
fn m0b_doctor_10g_budget_gate_precision() {
    use std::path::Path;
    use std::process::Command;

    let ui_manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let repo_root = ui_manifest_dir.parent().and_then(Path::parent).expect("repo root");
    let doctor = std::env::var_os("IMP_DOCTOR_SH")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| repo_root.join("tools/verify/doctor.sh"));
    assert!(
        doctor.is_file(),
        "doctor.sh must exist at {}",
        doctor.display()
    );
    let verifiers_dir = doctor.parent().expect("verifiers dir");
    let in_runfiles = !repo_root.join("Cargo.toml").is_file();
    if in_runfiles
        && !Command::new("python3")
            .arg("--version")
            .output()
            .is_ok_and(|o| o.status.success())
    {
        eprintln!("skipping doctor.sh #10g subprocess check: python3 unavailable in sandbox");
        return;
    }

    // 0. Regression lock for `tools/verify/_js_minify.py`: regex literals opening `${...}` template
    // interpolations (spaces, `/*...*/`, escaped slashes, nested templates), property-access
    // keywords (`obj.default / 2`), and CSS quoted string literals (`content: " > "`, `'a, b; }'`).
    let minifier_check = Command::new("python3")
        .env("PYTHONDONTWRITEBYTECODE", "1")
        .arg("-c")
        .arg(
            r#"
import sys
sys.path.insert(0, sys.argv[1])
from _js_minify import minify_css, minify_js

js_cases = [
    ("const s = `${/[ ]/.test(u)}`;", "const s=`${/[ ]/.test(u)}`;"),
    ("const s = `${/a  b/.test(x)}`;", "const s=`${/a  b/.test(x)}`;"),
    (r"const s = `${/a\/b/.test(x)}`;", r"const s=`${/a\/b/.test(x)}`;"),
    ("const s = `${/a/ /*b*/.test(u)}`;", "const s=`${/a/.test(u)}`;"),
    ("const s = `${/a/*b*/.test(u)}`;", "const s=`${/a/ *b*/.test(u)}`;"),
    ("const s = `${/a/*b}`;", "const s=`${/a/ *b}`;"),
    (r"const s = `${/a\/\*b\*\//.test(u)}`;", r"const s=`${/a\/\*b\*\//.test(u)}`;"),
    ("const s = `${x}${/[  / ]/gi.test(y)}`;", "const s=`${x}${/[  / ]/gi.test(y)}`;"),
    ("const s = `${`${/  /.test(z)}`}`;", "const s=`${`${/  /.test(z)}`}`;"),
    ("const n = obj.default / 2 + obj.in / 3;", "const n=obj.default/2+obj.in/3;"),
    ("if (a) /x  y/.test(b);", "if(a)/x  y/.test(b);"),
]
for raw, want in js_cases:
    got = minify_js(raw)
    assert got == want, f"{raw!r} -> {got!r} != {want!r}"

css_raw = "a::after { content: \" > \"; --sep: 'a, b; }'; margin: 0 /* comment */ 4px; width: calc(100% - 2px); }"
css_want = "a::after{content:\" > \";--sep:'a, b; }';margin:0 4px;width:calc(100% - 2px)}\n"
got_css = minify_css(css_raw)
assert got_css == css_want, f"{got_css!r} != {css_want!r}"
"#,
        )
        .arg(verifiers_dir)
        .output()
        .expect("run _js_minify.py check");
    assert!(
        minifier_check.status.success(),
        "_js_minify.py regression check failed:\n{}",
        String::from_utf8_lossy(&minifier_check.stderr)
    );

    if in_runfiles {
        // Under sandboxed runfiles, `_js_minify.py` ran above; stage a self-contained scratch
        // `tools/verify/` + hermetic `cargo` stub (matching `parallel_litmus_test.rs`) and run `#10g`.
        let fix = tempfile::tempdir().expect("tempdir");
        let root = fix.path();
        std::fs::write(
            root.join("Cargo.toml"),
            "[workspace]\nmembers = [\"core\", \"imp\"]\n",
        )
        .unwrap();
        std::fs::write(root.join("AGENTS.md"), "# Agents\n").unwrap();
        for dir in [
            "core/src/plugin",
            "imp/src",
            "packages",
            "tools/verify",
            "bin",
            "clients/web/dist",
            "clients/web/theme",
            "clients/web/src",
        ] {
            std::fs::create_dir_all(root.join(dir)).unwrap();
        }
        let vdir = root.join("tools/verify");
        let scratch_doctor = vdir.join("doctor.sh");
        std::fs::copy(&doctor, &scratch_doctor).unwrap();
        std::fs::copy(
            doctor.with_file_name("_js_minify.py"),
            vdir.join("_js_minify.py"),
        )
        .unwrap();
        std::fs::copy(
            doctor.with_file_name("_path_guards.py"),
            vdir.join("_path_guards.py"),
        )
        .unwrap();
        for name in ["compile.sh", "test.sh", "mutants.sh", "README.md"] {
            std::fs::write(vdir.join(name), "#!/usr/bin/env bash\nexit 0\n").unwrap();
        }
        let cargo_stub = root.join("bin/cargo");
        std::fs::write(&cargo_stub, "#!/usr/bin/env bash\nexit 0\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&cargo_stub, std::fs::Permissions::from_mode(0o755)).unwrap();
            std::fs::set_permissions(&scratch_doctor, std::fs::Permissions::from_mode(0o755))
                .unwrap();
        }
        for (pkg, name) in [
            ("core", "impromptu-core"),
            ("imp", "impromptu"),
        ] {
            std::fs::write(
                root.join(format!("{pkg}/Cargo.toml")),
                format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n"),
            )
            .unwrap();
        }
        std::fs::write(
            root.join("core/src/plugin/protocol.rs"),
            "pub struct ToolDecl;\npub struct EmitMsg;\n",
        )
        .unwrap();
        std::fs::write(root.join("README.md"), "# Fixture\n").unwrap();
        std::fs::write(
            root.join("core/README.md"),
            "# Core\nSee packages/README.md, imp/README.md, and src/lib.rs.\n",
        )
        .unwrap();
        std::fs::write(root.join("imp/README.md"), "# Imp\nSee core/README.md, packages/README.md, imp/src/lib.rs, imp/src/lifecycle.rs, and imp/src/bin/imp.rs.\n").unwrap();
        std::fs::write(root.join("packages/README.md"), "# Plugins\n").unwrap();
        std::fs::write(root.join("clients/web/theme/tokens.css"), "@layer tokens{}\n").unwrap();
        std::fs::write(
            root.join("clients/web/src/frame.rs"),
            "fn build_frame_csp_with_base_path() -> Result<String, String> { Ok(format!(\"default-src 'none'; connect-src 'none'; sandbox allow-scripts\")) }\n",
        )
        .unwrap();
        let path_with_stub = {
            let mut paths = vec![root.join("bin")];
            if let Some(existing) = std::env::var_os("PATH") {
                paths.extend(std::env::split_paths(&existing));
            }
            std::env::join_paths(paths).unwrap()
        };
        let out = Command::new("bash")
            .arg(&scratch_doctor)
            .arg("--strict")
            .arg("--root")
            .arg(root)
            .env("PATH", path_with_stub)
            .output()
            .expect("run doctor.sh under runfiles");
        let combined = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(
            !out.status.success() && combined.contains("missing packed clients/web/dist/theme.css"),
            "{combined}"
        );
        return;
    }

    let fix = tempfile::tempdir().expect("tempdir");
    let root = fix.path();
    for f in ["Cargo.toml", "AGENTS.md"] {
        std::fs::copy(repo_root.join(f), root.join(f)).unwrap();
    }
    for dir in ["core/src/plugin", "imp/src", "packages/fixture/src", "packages/fixture/tests"] {
        std::fs::create_dir_all(root.join(dir)).unwrap();
    }
    for rel in ["core/Cargo.toml", "imp/Cargo.toml"] {
        std::fs::copy(repo_root.join(rel), root.join(rel)).unwrap();
    }
    std::fs::write(
        root.join("core/src/plugin/protocol.rs"),
        "pub struct ToolDecl;\npub struct EmitMsg;\n",
    )
    .unwrap();
    std::fs::write(root.join("README.md"), "# Fixture\n").unwrap();
    std::fs::write(
        root.join("core/README.md"),
        "# Core\nSee packages/README.md, imp/README.md, and src/lib.rs.\n",
    )
    .unwrap();
    std::fs::write(
        root.join("imp/README.md"),
        "# Imp\nSee core/README.md, packages/README.md, imp/src/lib.rs, imp/src/lifecycle.rs, and imp/src/bin/imp.rs.\n",
    )
    .unwrap();
    std::fs::write(
        root.join("packages/README.md"),
        "# Plugins\npackages/fixture/ Shell Fs Turn Cron NetEvents CompactionRuntime LoopBreaker Skills Console Telemetry Tracing Tape\n",
    )
    .unwrap();
    std::fs::write(root.join("packages/fixture/README.md"), "# fixture\n").unwrap();
    std::fs::write(
        root.join("packages/fixture/Cargo.toml"),
        "[package]\nname = \"fixture\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    )
    .unwrap();
    std::fs::create_dir_all(root.join("tools/verify")).unwrap();
    for entry in std::fs::read_dir(repo_root.join("tools/verify")).unwrap() {
        let p = entry.unwrap().path();
        if p.is_file() {
            std::fs::copy(&p, root.join("tools/verify").join(p.file_name().unwrap())).unwrap();
        }
    }
    std::fs::create_dir_all(root.join("clients/web/dist")).unwrap();
    for entry in std::fs::read_dir(ui_manifest_dir.join("dist")).unwrap() {
        let p = entry.unwrap().path();
        if p.is_file() {
            std::fs::copy(&p, root.join("clients/web/dist").join(p.file_name().unwrap())).unwrap();
        }
    }
    std::fs::create_dir_all(root.join("clients/web/theme")).unwrap();
    std::fs::copy(
        ui_manifest_dir.join("theme/tokens.css"),
        root.join("clients/web/theme/tokens.css"),
    )
    .unwrap();
    std::fs::create_dir_all(root.join("clients/web/src")).unwrap();
    std::fs::copy(
        ui_manifest_dir.join("src/frame.rs"),
        root.join("clients/web/src/frame.rs"),
    )
    .unwrap();

    // Deterministic high-entropy pseudo-random base62 payload (~52 KiB after gzip -9).
    let make_blob = |seed: u64, len: usize| -> String {
        const ALPHA: &[u8] = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
        let mut s = seed;
        let mut out = String::with_capacity(len);
        for _ in 0..len {
            s ^= s << 13;
            s ^= s >> 7;
            s ^= s << 17;
            out.push(ALPHA[(s as usize) % ALPHA.len()] as char);
        }
        out
    };
    let put_js = |ts_rel: &str, js_rel: &str, body: &str| {
        let tp = root.join(ts_rel);
        let jp = root.join(js_rel);
        std::fs::create_dir_all(tp.parent().unwrap()).unwrap();
        std::fs::create_dir_all(jp.parent().unwrap()).unwrap();
        std::fs::write(&tp, "export const X = 1;\n").unwrap();
        std::fs::write(
            &jp,
            format!(
                "// Code generated by tsc from {ts_rel}. DO NOT EDIT.\n// @generated\n{body}\n"
            ),
        )
        .unwrap();
    };
    let run_doctor = || -> (bool, String) {
        let out = Command::new("bash")
            .arg(&doctor)
            .arg("--strict")
            .arg("--root")
            .arg(root)
            .output()
            .expect("run doctor.sh");
        let combined = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        (out.status.success(), combined)
    };

    // 1. Excluded files (`transports/memory.js`, `sw.js`, `plot_math.js`) and
    // stripped JSDoc/line comments/whitespace must NOT trip either the `<= 12 KiB` per-module or
    // `<= 124 KiB` cumulative unmangled-stripped `@imp/core` budget.
    let blob = make_blob(0x9e37_79b9_7f4a_7c15, 100_000);
    let huge = format!("export const PAYLOAD = '{blob}';");
    put_js(
        "clients/web/core/transports/memory.ts",
        "clients/web/core/dist/transports/memory.js",
        &huge,
    );
    put_js(
        "clients/web/core/transports/memory.ts",
        "clients/web/core/transports/dist/memory.js",
        &huge,
    );
    put_js("clients/web/core/sw.ts", "clients/web/core/dist/sw.js", &huge);
    put_js("clients/web/core/plot_math.ts", "clients/web/core/dist/plot_math.js", &huge);
    put_js(
        "clients/web/core/tiny.ts",
        "clients/web/core/dist/tiny.js",
        &format!("/* {blob} */\n// {blob}\nexport const ok = `${{/[ ]/.test(' ')}}`;"),
    );
    let (_, out1) = run_doctor();
    assert!(
        out1.contains("=== [arch-audit]"),
        "doctor.sh must reach [arch-audit]:\n{out1}"
    );
    assert!(
        !out1.contains("bundle-and-supply-chain"),
        "excluded core files or comments tripped #10g:\n{out1}"
    );

    // 2. Per-module gate: a single `clients/web/core/dist/foo.js` > 12 KiB stripped-gz (well under 124 KiB
    // cumulative) fails closed with exit 1.
    let single_bloat = make_blob(0x517c_c1b7_2722_0a95, 20_000);
    put_js(
        "clients/web/core/foo.ts",
        "clients/web/core/dist/foo.js",
        &format!("export const F = '{single_bloat}';"),
    );
    let (ok2, out2) = run_doctor();
    assert!(
        !ok2 && out2.contains("exceeds 12KiB (12288B) per-module budget"),
        "expected 12KiB per-module failure:\n{out2}"
    );
    assert!(
        !out2.contains("exceeds 124KiB (126976B) budget"),
        "single ~15KiB module must not trip 124KiB cumulative gate:\n{out2}"
    );
    std::fs::remove_file(root.join("clients/web/core/foo.ts")).unwrap();
    std::fs::remove_file(root.join("clients/web/core/dist/foo.js")).unwrap();

    // 3. Main-thread (`<= 116 KiB`, excl. `host/sse_worker.js`) & cumulative (`<= 124 KiB`) gates:
    // 11 main-thread modules (~10.7 KiB each, ~117.7 KiB joint) pass the per-module and 124 KiB
    // cumulative gates while failing the 116 KiB main-thread gate; adding a 12th (~128.4 KiB joint)
    // also fails 124 KiB; putting the 11th module in `clients/web/core/host/dist/sse_worker.js` (~107.0 KiB
    // main-thread, ~117.7 KiB cumulative) passes both.
    for idx in 0..11_u64 {
        let chunk = make_blob(
            0x94d0_49bb_1331_11eb ^ (idx + 1).wrapping_mul(0x1000_0003),
            14_550,
        );
        put_js(
            &format!("clients/web/core/mod{idx}.ts"),
            &format!("clients/web/core/dist/mod{idx}.js"),
            &format!("export const M{idx} = '{chunk}';"),
        );
    }
    let (ok2a, out2a) = run_doctor();
    assert!(
        !ok2a && out2a.contains("exceeds 116KiB (118784B) budget"),
        "expected 116KiB main-thread failure:\n{out2a}"
    );
    assert!(
        !out2a.contains("exceeds 124KiB (126976B) budget"),
        "~117.7KiB must not trip 124KiB cumulative gate:\n{out2a}"
    );
    {
        let idx = 11_u64;
        let chunk = make_blob(
            0x94d0_49bb_1331_11eb ^ (idx + 1).wrapping_mul(0x1000_0003),
            14_550,
        );
        put_js(
            &format!("clients/web/core/mod{idx}.ts"),
            &format!("clients/web/core/dist/mod{idx}.js"),
            &format!("export const M{idx} = '{chunk}';"),
        );
    }
    let (ok2b, out2b) = run_doctor();
    assert!(
        !ok2b
            && out2b.contains("exceeds 116KiB (118784B) budget")
            && out2b.contains("exceeds 124KiB (126976B) budget"),
        "expected 116KiB + 124KiB cumulative failure:\n{out2b}"
    );
    assert!(
        !out2b.contains("exceeds 12KiB (12288B) per-module budget"),
        "sub-12KiB modules must not trip per-module gate:\n{out2b}"
    );
    for idx in 10..12_u64 {
        std::fs::remove_file(root.join(format!("clients/web/core/mod{idx}.ts"))).unwrap();
        std::fs::remove_file(root.join(format!("clients/web/core/dist/mod{idx}.js"))).unwrap();
    }
    let worker_chunk = make_blob(0x94d0_49bb_1331_11eb ^ 99_u64.wrapping_mul(0x1000_0003), 14_550);
    put_js(
        "clients/web/core/host/sse_worker.ts",
        "clients/web/core/host/dist/sse_worker.js",
        &format!("export const W = '{worker_chunk}';"),
    );
    let (_, out2c) = run_doctor();
    assert!(
        !out2c.contains("bundle-and-supply-chain"),
        "off-main-thread host/sse_worker.js must count only toward 122KiB cumulative cap:\n{out2c}"
    );
    std::fs::remove_file(root.join("clients/web/core/host/sse_worker.ts")).unwrap();
    std::fs::remove_file(root.join("clients/web/core/host/dist/sse_worker.js")).unwrap();
    for idx in 0..10_u64 {
        std::fs::remove_file(root.join(format!("clients/web/core/mod{idx}.ts"))).unwrap();
        std::fs::remove_file(root.join(format!("clients/web/core/dist/mod{idx}.js"))).unwrap();
    }

    // 3b. Tampered `asset_manifest_hash` and drifted `embedded_assets.in` both fail closed.
    let saved_manifest = std::fs::read_to_string(root.join("clients/web/dist/asset_manifest.json")).unwrap();
    let mut mval: serde_json::Value = serde_json::from_str(&saved_manifest).unwrap();
    let fake_hash = if mval["asset_manifest_hash"]
        .as_str()
        .unwrap_or("")
        .starts_with('0')
    {
        "1111111111111111"
    } else {
        "0000000000000000"
    };
    mval["asset_manifest_hash"] = serde_json::json!(fake_hash);
    mval["ui_version"] = serde_json::json!(fake_hash);
    std::fs::write(root.join("clients/web/dist/asset_manifest.json"), mval.to_string()).unwrap();
    let (ok_mh, out_mh) = run_doctor();
    assert!(
        !ok_mh && out_mh.contains("does not match canonical hash of assets table"),
        "expected tampered asset_manifest_hash failure:\n{out_mh}"
    );
    std::fs::write(root.join("clients/web/dist/asset_manifest.json"), &saved_manifest).unwrap();

    let saved_emb = std::fs::read_to_string(root.join("clients/web/dist/embedded_assets.in")).unwrap();
    std::fs::write(root.join("clients/web/dist/embedded_assets.in"), "&[]\n").unwrap();
    let (ok_emb, out_emb) = run_doctor();
    assert!(
        !ok_emb && out_emb.contains("embedded_assets.in keys drifted from asset_manifest.json"),
        "expected drifted embedded_assets.in failure:\n{out_emb}"
    );
    std::fs::write(root.join("clients/web/dist/embedded_assets.in"), &saved_emb).unwrap();

    // 4. boot.css (> 8 KiB gz), critical boot pack (> 30 KiB gz), theme.css (> 4 KiB gz), and
    // missing theme.css all fail closed with exit 1.
    let saved_boot_css = std::fs::read(root.join("clients/web/dist/boot.css")).unwrap();
    let blob_boot_css = make_blob(0x6c62_272e_07bb_0142, 14_000);
    std::fs::write(
        root.join("clients/web/dist/boot.css"),
        format!("@layer base{{:root{{--b:'{blob_boot_css}'}}}}\n"),
    )
    .unwrap();
    let (ok_bcss, out_bcss) = run_doctor();
    assert!(
        !ok_bcss && out_bcss.contains("exceeds 8KiB (8192B) budget"),
        "expected 8KiB boot.css failure:\n{out_bcss}"
    );
    std::fs::write(root.join("clients/web/dist/boot.css"), &saved_boot_css).unwrap();

    let saved_boot_js = std::fs::read(root.join("clients/web/dist/boot.js")).unwrap();
    let blob_boot_js = make_blob(0xd6e8_feb8_6659_fd93, 45_000);
    std::fs::write(
        root.join("clients/web/dist/boot.js"),
        format!(
            "// Code generated by tsc from clients/web/theme/index.ts (packed by build_frontend.sh). DO NOT EDIT.\nexport const B = '{blob_boot_js}';\n"
        ),
    )
    .unwrap();
    let (ok_bjs, out_bjs) = run_doctor();
    assert!(
        !ok_bjs && out_bjs.contains("exceeds 30KiB (30720B) budget"),
        "expected 30KiB critical boot failure:\n{out_bjs}"
    );
    std::fs::write(root.join("clients/web/dist/boot.js"), &saved_boot_js).unwrap();

    let blob3 = make_blob(0x2545_f491_4f6c_dd1d, 8_000);
    std::fs::write(
        root.join("clients/web/dist/theme.css"),
        format!(":root{{--imp-extra:'{blob3}'}}\n"),
    )
    .unwrap();
    let (ok3, out3) = run_doctor();
    assert!(
        !ok3 && out3.contains("exceeds 4KiB (4096B) budget"),
        "expected 4KiB theme.css failure:\n{out3}"
    );

    std::fs::remove_file(root.join("clients/web/dist/theme.css")).unwrap();
    let (ok4, out4) = run_doctor();
    assert!(
        !ok4 && out4.contains("missing packed clients/web/dist/theme.css"),
        "expected missing theme.css failure:\n{out4}"
    );
}
