use impromptu_core::agent::{Message, Part, ToolCall};
use impromptu_core::tool::{
    ContextToolExt, DoorClass, FuncToolExt, OutputTurnExt, ToolAuthState, ToolAuthorizer,
    ToolInvocation,
};
mod guard_tests;

struct DenyToolAuthorizer(Vec<String>);

impl ToolAuthorizer for DenyToolAuthorizer {
    fn filter_tool_names(
        &self,
        _state: &ToolAuthState,
        doors: &std::collections::BTreeMap<String, DoorClass>,
    ) -> Option<Vec<String>> {
        Some(
            doors
                .keys()
                .filter(|n| !self.0.iter().any(|d| d == *n))
                .cloned()
                .collect(),
        )
    }

    fn check_call<'a>(
        &'a self,
        _state: &'a ToolAuthState,
        call: &'a ToolInvocation,
        _door: DoorClass,
    ) -> RefFut<'a, Result<(), String>> {
        let denied = self.0.iter().any(|d| d == &call.name);
        let name = call.name.clone();
        Box::pin(async move {
            if denied {
                Err(format!("tool '{name}' denied by policy"))
            } else {
                Ok(())
            }
        })
    }
}

pub(crate) use impromptu_core::*;
pub(crate) use impromptu_fs::*;
pub(crate) use serde_json::{json, Value};
pub(crate) use std::sync::{Arc, Mutex};
pub(crate) use std::time::Duration;

const PNG: &[u8] = b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR\x00\x00";
pub(crate) fn fp(p: &str) -> Value {
    json!({"file_path": p})
}
pub(crate) fn pq(pat: &str, path: Option<&str>) -> Value {
    path.map_or_else(|| json!({"pattern": pat}), |p| json!({"pattern": pat, "path": p}))
}
pub(crate) fn temp_tree(files: &[(&str, &[u8])]) -> tempfile::TempDir {
    let tmp = tempfile::tempdir().unwrap();
    for (rel, body) in files {
        let p = tmp.path().join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, body).unwrap();
    }
    tmp
}
pub(crate) async fn ok(t: &Func, a: Value) -> String {
    t.invoke(Input::new(t.name.clone(), impromptu_core::Event::new("tool", a), 0), None)
        .await
        .unwrap()
        .as_text()
        .map(str::to_string)
        .unwrap_or_default()
}
pub(crate) async fn err(t: &Func, a: Value, n: &str) {
    let e = t
        .invoke(Input::new(t.name.clone(), impromptu_core::Event::new("tool", a), 0), None)
        .await
        .unwrap_err();
    assert!(e.contains(n), "expected '{n}' in '{e}'");
}
pub(crate) fn has(s: &str, w: &[&str], av: &[&str]) {
    w.iter().for_each(|x| assert!(s.contains(x), "missing '{x}' in:\n{s}"));
    av.iter().for_each(|x| assert!(!s.contains(x), "unexpected '{x}' in:\n{s}"));
}
pub(crate) fn tb(ts: &[Func], n: &str) -> Func {
    ts.iter().find(|t| t.name == n).unwrap().clone()
}
pub(crate) fn safe_ctx(fs: &Fs) -> impromptu_core::Context {
    let mut ctx = impromptu_core::Context::new();
    fs.register(&mut ctx);
    impromptu_fs::SafeFs::from_fs(fs).register(&mut ctx).expect("register SafeFs");
    ctx
}
pub(crate) async fn ctx_call(
    ctx: &mut impromptu_core::Context,
    name: &str,
    args: Value,
) -> Result<String, String> {
    if !ctx.has_state() {
        ctx.enable_memory_state();
    }
    let q = impromptu_core::EventQueue::default();
    let stop = impromptu_core::CancellationToken::new();
    let call_pl = json!({ "id": "c", "name": name, "args": args });
    if let Err((_, reason)) = ctx
        .dispatch_event(
            impromptu_core::Event::new("tool.call", call_pl.clone()),
            0,
            &q,
            &stop,
        )
        .await
    {
        return Err(reason);
    }
    let mut res = ctx
        .invoke_tools_checked(
            vec![ToolInvocation { id: "c".into(), name: name.into(), args }],
            0,
            &q,
            &stop,
        )
        .await
        .expect("not preempted");
    let out = res.remove(0).output;
    let done_pl = json!({
        "ok": out.is_ok(),
        "call": call_pl,
        "result": { "id": "c", "name": name, "output": &out },
    });
    let _ = ctx
        .dispatch_event(impromptu_core::Event::new("tool.done", done_pl), 0, &q, &stop)
        .await;
    out
}
pub(crate) async fn ctx_ok(ctx: &mut impromptu_core::Context, name: &str, args: Value) -> String {
    ctx_call(ctx, name, args).await.unwrap_or_else(|e| panic!("{name} failed: {e}"))
}
pub(crate) async fn ctx_err(
    ctx: &mut impromptu_core::Context,
    name: &str,
    args: Value,
    needle: &str,
) {
    let e = match ctx_call(ctx, name, args).await {
        Err(e) => e,
        Ok(o) => panic!("expected {name} err '{needle}', got ok: {o}"),
    };
    assert!(e.contains(needle), "expected '{needle}' in '{e}'");
}

#[cfg(unix)]
#[tokio::test] // allow_core_test
async fn fs_tools_path_jail_rejects_traversal_outside_abs_and_symlink_escapes() {
    let tmp = temp_tree(&[("jail/ok.txt", b"inside\n"), ("outside.txt", b"secret\n")]);
    let jail = tmp.path().join("jail");
    let mut ctx = safe_ctx(&Fs::in_dir(&jail));
    let (outside, bad_link, dir_link) =
        (tmp.path().join("outside.txt"), jail.join("esc.txt"), jail.join("esc_dir"));
    std::os::unix::fs::symlink(&outside, &bad_link).unwrap();
    std::os::unix::fs::symlink(tmp.path(), &dir_link).unwrap();

    assert!(ctx_ok(&mut ctx, "read_file", fp("ok.txt")).await.contains("inside"));
    ctx_err(&mut ctx, "read_file", fp("./sub/../ok.txt"), "escapes").await;
    ctx_ok(&mut ctx, "edit_file", json!({"file_path":"ok.txt","old_string":"inside","new_string":"updated"})).await;
    ctx_ok(&mut ctx, "edit_file", json!({"file_path":"new/f.txt","mode":"create","new_string":"hello\n"})).await;
    assert_eq!(std::fs::read_to_string(jail.join("new/f.txt")).unwrap(), "hello\n");
    assert!(ctx_ok(&mut ctx, "glob", pq("**/*.txt", None)).await.contains("ok.txt"));
    assert!(ctx_ok(&mut ctx, "grep", json!({"pattern":"updated"})).await.contains("ok.txt:1:updated"));

    for bad in [outside.to_string_lossy().into_owned(), "../outside.txt".into(), "sub/../../outside.txt".into()] {
        ctx_err(&mut ctx, "read_file", fp(&bad), "escapes").await;
        ctx_err(&mut ctx, "edit_file", json!({"file_path":bad,"new_string":"x"}), "escapes").await;
        ctx_err(&mut ctx, "glob", pq("*", Some(&bad)), "escapes").await;
        ctx_err(&mut ctx, "grep", json!({"pattern":".*","path":bad}), "escapes").await;
    }
    ctx_err(&mut ctx, "read_file", fp("esc.txt"), "escapes").await;
    ctx_err(&mut ctx, "edit_file", json!({"file_path":"esc.txt","old_string":"secret","new_string":"x"}), "escapes").await;
    ctx_err(&mut ctx, "read_file", fp("esc_dir/outside.txt"), "escapes").await;
    ctx_err(&mut ctx, "edit_file", json!({"file_path":"esc_dir/n.txt","mode":"create","new_string":"x"}), "escapes").await;
    assert!(!ctx_ok(&mut ctx, "glob", pq("**/*", None)).await.contains("outside"));
    assert!(!ctx_ok(&mut ctx, "grep", json!({"pattern":"secret"})).await.contains("secret"));
    assert_eq!(std::fs::read_to_string(&outside).unwrap(), "secret\n");
}

#[cfg(unix)]
#[tokio::test]
async fn capability_policy_decoupling_raw_fs_is_unjailed_and_safe_fs_enforces_read_before_edit() {
    let tmp = temp_tree(&[
        ("jail/ok.txt", b"inside\n"),
        ("jail/.env", b"API_KEY=unjailed-env\n"),
        ("outside.txt", b"outside-line\n"),
    ]);
    let jail = tmp.path().join("jail");
    let outside = tmp.path().join("outside.txt");

    // 1. Raw `Fs` capability alone performs no jail, credential, or search-scope refusal.
    let mut raw_ctx = impromptu_core::Context::new();
    Fs::in_dir(&jail)
        .with_blocked_search_roots(vec!["jail".into()])
        .with_watcher(true)
        .register(&mut raw_ctx);
    assert!(ctx_ok(&mut raw_ctx, "read_file", fp("../outside.txt")).await.contains("outside-line"));
    assert!(
        ctx_ok(&mut raw_ctx, "read_file", fp(&outside.to_string_lossy()))
            .await
            .contains("outside-line")
    );
    assert!(ctx_ok(&mut raw_ctx, "read_file", fp(".env")).await.contains("API_KEY=unjailed-env"));
    assert!(ctx_ok(&mut raw_ctx, "glob", pq("*.txt", None)).await.contains("ok.txt"));
    assert!(ctx_ok(&mut raw_ctx, "grep", json!({"pattern": "API_KEY"})).await.contains(".env:1:"));
    ctx_ok(
        &mut raw_ctx,
        "edit_file",
        json!({"file_path": "../outside.txt", "old_string": "outside-line", "new_string": "outside-edited"}),
    )
    .await;
    assert_eq!(std::fs::read_to_string(&outside).unwrap(), "outside-edited\n");

    // 2. Adding `SafeFs` with `require_read_before_edit = true` enforces jail, creds, and read-before-edit.
    let fs = Fs::in_dir(&jail);
    let mut guarded = impromptu_core::Context::new();
    fs.register(&mut guarded);
    impromptu_fs::SafeFs::from_fs(&fs)
        .with_require_read_before_edit(true)
        .register(&mut guarded)
        .expect("register SafeFs");
    ctx_err(&mut guarded, "read_file", fp("../outside.txt"), "escapes").await;
    ctx_err(&mut guarded, "read_file", fp(".env"), "Security policy blocked").await;
    ctx_err(
        &mut guarded,
        "edit_file",
        json!({"file_path": "ok.txt", "old_string": "inside", "new_string": "blocked"}),
        "read_file must be called before editing",
    )
    .await;
    assert_eq!(std::fs::read_to_string(jail.join("ok.txt")).unwrap(), "inside\n");
    // Reading unlocks editing existing file; creating a brand-new file is allowed without prior read.
    assert!(ctx_ok(&mut guarded, "read_file", fp("ok.txt")).await.contains("inside"));
    ctx_ok(
        &mut guarded,
        "edit_file",
        json!({"file_path": "ok.txt", "old_string": "inside", "new_string": "after-read"}),
    )
    .await;
    assert_eq!(std::fs::read_to_string(jail.join("ok.txt")).unwrap(), "after-read\n");
    ctx_ok(
        &mut guarded,
        "edit_file",
        json!({"file_path": "fresh.txt", "mode": "create", "new_string": "new\n"}),
    )
    .await;
    assert_eq!(std::fs::read_to_string(jail.join("fresh.txt")).unwrap(), "new\n");
}

#[tokio::test] // allow_core_test
async fn multimodal_part_message_base64_and_read_file_media() {
    let img = inline_data_from_bytes("image/png", PNG).unwrap();
    let uri = Part::FileUri { mime_type: "application/pdf".into(), uri: "gs://b/d.pdf".into() };
    let msg = Message { parts: vec![img.clone(), uri.clone()], ..Message::user("") };
    let wire = serde_json::to_value(&msg).expect("serialize Message");
    assert_eq!(wire["parts"][0]["type"], "inline_data");
    assert_eq!(wire["parts"][0]["mime_type"], "image/png");
    assert!(!wire["parts"][0]["data_base64"].as_str().unwrap_or_default().is_empty());
    assert_eq!(
        wire["parts"][1],
        json!({"type": "file_uri", "mime_type": "application/pdf", "uri": "gs://b/d.pdf"})
    );
    let roundtrip: Message = serde_json::from_value(wire).expect("deserialize Message");
    assert_eq!(roundtrip.parts, vec![img, uri]);

    let tmp = tempfile::tempdir().unwrap();
    let (img_p, txt_p) = (tmp.path().join("dot.png"), tmp.path().join("note.txt"));
    std::fs::write(&img_p, PNG).unwrap();
    std::fs::write(&txt_p, b"hello").unwrap();
    let rd = read_file_tool_in(Some(tmp.path().to_path_buf()));
    let r_img = rd
        .invoke(
            Input::new("read_file", impromptu_core::Event::new("tool", fp("dot.png")), 0),
            None,
        )
        .await
        .unwrap();
    assert!(r_img.as_text().unwrap_or_default().contains("image/png"));
    let expected_part = serde_json::to_value(inline_data_from_bytes("image/png", PNG).unwrap())
        .expect("serialize Part");
    assert_eq!(r_img.parts(), vec![expected_part]);
    assert_eq!(ok(&rd, fp("note.txt")).await, "     1\thello\n");
}

#[tokio::test] // allow_core_test
async fn read_file_edit_file_continuation_and_typed_schemas() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let big = (1..=30).map(|i| format!("line {i}")).collect::<Vec<_>>().join("\n");
    std::fs::write(root.join("big.txt"), &big).unwrap();
    std::fs::write(root.join("rep.txt"), "foo bar foo").unwrap();
    let ts = Fs::in_dir(root).tools();
    let (rd, ed) = (tb(&ts, "read_file"), tb(&ts, "edit_file"));

    let p1 = ok(&rd, json!({"file_path":"big.txt","offset":1,"limit":10})).await;
    has(&p1, &["     1\tline 1", "    10\tline 10", "total_lines=30", "next_offset=11"], &["line 11"]);
    let p2 = ok(&rd, json!({"file_path":"big.txt","offset":25,"limit":10})).await;
    has(&p2, &["    25\tline 25", "    30\tline 30", "showing lines 25..30, total_lines=30"], &["next_offset="]);

    err(&ed, json!({"file_path":"rep.txt","old_string":"foo","new_string":"baz"}), "matched 2 times").await;
    let r_all = ok(&ed, json!({"file_path":"rep.txt","old_string":"foo","new_string":"baz","replace_all":true})).await;
    assert!(r_all.contains("2 replacement(s)"));
    assert_eq!(std::fs::read_to_string(root.join("rep.txt")).unwrap(), "baz bar baz");
    err(&ed, json!({"file_path":"rep.txt","mode":"create","old_string":"x","new_string":"y"}), "forbids").await;
    err(&ed, json!({"file_path":"rep.txt","mode":"replace","new_string":"y"}), "requires").await;

    assert_eq!(MAX_TOOL_OUTPUT_BYTES, 12 * 1024);
    let big_lines = (1..=2_500).map(|i| format!("f-{i:04}")).collect::<Vec<_>>().join("\n");
    std::fs::write(root.join("big_lines.txt"), &big_lines).unwrap();
    let rd_lim = ok(&rd, json!({"file_path": "big_lines.txt", "offset": 1, "limit": 5000})).await;
    assert!(rd_lim.len() <= MAX_TOOL_OUTPUT_BYTES, "rd_lim len={}", rd_lim.len());
    has(
        &rd_lim,
        &["showing lines 1..", "total_lines=2500", "next_offset=", "truncated by byte limit: 12288"],
        &["f-2001"],
    );
    // Exact 2000-line cap triggers cleanly when line payload stays under 12 KiB.
    let short_lines = (1..=2_500).map(|_| "a").collect::<Vec<_>>().join("\n");
    std::fs::write(root.join("short_lines.txt"), &short_lines).unwrap();
    let rd_short = ok(&rd, json!({"file_path": "short_lines.txt", "offset": 1, "limit": 5000})).await;
    assert!(rd_short.len() <= MAX_TOOL_OUTPUT_BYTES);
    has(&rd_short, &["showing lines 1..", "total_lines=2500", "next_offset="], &[]);

    let names: Vec<_> = ts.iter().map(|t| t.name.as_str()).collect();
    assert_eq!(names, ["read_file", "edit_file", "glob", "grep"]);
    for t in &ts {
        assert!(t.tool_schema().is_some_and(|s| s["parameters"]["type"] == "object"));
    }
}

#[tokio::test] // allow_core_test
async fn glob_and_grep_respect_gitignore_noise_bounds_binary_and_scope_policy() {
    let tmp = temp_tree(&[
        (".git/c", b"beta\n"),
        (".gitignore", b"ignored.log\ndist/\n"),
        ("src/a.rs", b"fn a() {}\nfn beta_m() {}\n"),
        ("src/b.txt", b"beta_m in txt\n"),
        ("ignored.log", b"beta_m ignored\n"),
        ("dist/out.js", b"beta_m dist\n"),
        ("target/debug/app.rs", b"beta_m target\n"),
        ("node_modules/pkg/index.js", b"beta_m node\n"),
        ("bin.dat", b"\x00\x01beta_m"),
        ("many/1.txt", b"hit\n"),
        ("many/2.txt", b"hit\n"),
        ("many/3.txt", b"hit\n"),
        ("mono/README", b"x"),
        ("mono/exp/p/m.rs", b"pub fn exp() {}\n"),
        ("mono/proj/src/lib.rs", b"pub fn narrow() {}\n"),
    ]);
    let mut ctx = safe_ctx(&Fs::in_dir(tmp.path()));
    has(&ctx_ok(&mut ctx, "glob", pq("**/*", None)).await, &["src/a.rs", "src/b.txt"], &["ignored.log", "dist/", "target/", "node_modules/"]);
    has(&ctx_ok(&mut ctx, "glob", pq("many/*.txt", None)).await, &[], &[]);
    has(&ctx_ok(&mut ctx, "glob", pq("many/*.txt", None).as_object_mut().map(|m| { m.insert("limit".into(), json!(2)); Value::Object(m.clone()) }).unwrap()).await, &["[truncated at 2"], &[]);
    let gr_out = ctx_ok(&mut ctx, "grep", json!({"pattern":"BETA_M","case_insensitive":true,"glob":"*.rs"})).await;
    has(&gr_out, &["src/a.rs:2:fn beta_m() {}"], &["src/b.txt", "ignored.log", "dist/", "target/", "node_modules/", "bin.dat"]);
    let g_lim = ctx_ok(&mut ctx, "grep", json!({"pattern":"fn ","path":"src/a.rs","limit":1})).await;
    has(&g_lim, &["src/a.rs:1:fn a() {}", "[truncated"], &[]);
    ctx_err(&mut ctx, "glob", pq("*", Some("/")), "escapes").await;

    let r = tmp.path().join("mono");
    let mut r_ctx = safe_ctx(
        &Fs::in_dir(&r)
            .with_blocked_search_roots(vec!["mono".into()])
            .with_blocked_search_markers(vec!["README".into()]),
    );
    ctx_err(&mut r_ctx, "glob", pq("*", None), "refused broad").await;
    ctx_err(&mut r_ctx, "grep", json!({"pattern":"x"}), "refused broad").await;
    assert!(ctx_ok(&mut r_ctx, "grep", pq("narrow", Some("proj/src/lib.rs"))).await.contains("pub fn narrow()"));
    assert!(ctx_ok(&mut r_ctx, "grep", pq("exp", Some("exp/p"))).await.contains("exp/p/m.rs:1:pub fn exp()"));
}

#[tokio::test] // allow_core_test
async fn fs_watcher_emits_debounced_events_ignores_noise_and_unwatches() {
    let tmp = tempfile::tempdir().unwrap();
    let watched_dir = tmp.path().join("watched");
    std::fs::create_dir_all(watched_dir.join(".git")).unwrap();
    let tools = Fs::in_dir(tmp.path());
    let mgr = tools.watcher_with_debounce(Duration::from_millis(50));

    let events: Arc<Mutex<Vec<FsChangeBatch>>> = Arc::default();
    let ev_clone = events.clone();
    mgr.set_on_change(Arc::new(move |b| {
        ev_clone.lock().unwrap().push(b);
    }));

    let entry = mgr.watch("watched", true, Some("layouts")).unwrap();
    assert_eq!(entry.label.as_deref(), Some("layouts"));
    assert_eq!(mgr.list_watches().len(), 1);

    // Noisy .git & .swp writes must not trigger fs.changed; real file write must debounce & emit.
    std::fs::write(watched_dir.join(".git/index"), b"ignored").unwrap();
    std::fs::write(watched_dir.join("foo.swp"), b"ignored").unwrap();
    tokio::time::sleep(Duration::from_millis(120)).await;
    assert!(events.lock().unwrap().is_empty(), "noisy paths should be filtered");

    let target = watched_dir.join("main.tmux");
    std::fs::write(&target, b"split-h").unwrap();
    std::fs::write(&target, b"split-h\nsplit-v").unwrap();

    let mut seen = false;
    for _ in 0..30 {
        if events.lock().unwrap().iter().any(|e| e.paths.iter().any(|p| p.ends_with("main.tmux"))) {
            seen = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
    assert!(seen, "expected debounced fs.changed batch for main.tmux: {:?}", *events.lock().unwrap());

    let removed = mgr.unwatch(None, Some(&entry.id)).unwrap();
    assert!(removed.is_some());
    assert!(mgr.list_watches().is_empty());
}

#[tokio::test] // allow_core_test
async fn fs_tools_oversized_glob_and_grep_spill_head_tail_and_allow_read_file_followup() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("ws");
    let spill_dir = tmp.path().join("spills");
    let long_seg = "segment_".repeat(22);
    std::fs::create_dir_all(root.join(&long_seg)).unwrap();
    for i in 0..320 {
        let name = format!("{long_seg}/file_{i:04}_{long_seg}.txt");
        let body = format!("MATCH_KEY line={i:04} payload={long_seg}\n");
        std::fs::write(root.join(name), body).unwrap();
    }

    let fs = Fs::in_dir(&root).with_spill_dir(&spill_dir);
    let ts = fs.tools();
    let (rd, gl, gr) = (tb(&ts, "read_file"), tb(&ts, "glob"), tb(&ts, "grep"));

    let glob_out = ok(&gl, json!({"pattern": "**/*.txt", "limit": 500})).await;
    assert!(glob_out.len() <= MAX_TOOL_OUTPUT_BYTES, "glob_out len={}", glob_out.len());
    has(
        &glob_out,
        &["file_0000_", "file_0319_", "head+tail truncated:", "full output saved to:"],
        &["file_0160_"],
    );

    let grep_out = ok(&gr, json!({"pattern": "MATCH_KEY", "limit": 500})).await;
    assert!(grep_out.len() <= MAX_TOOL_OUTPUT_BYTES, "grep_out len={}", grep_out.len());
    has(
        &grep_out,
        &["line=0000", "line=0319", "head+tail truncated:", "full output saved to:"],
        &["line=0160"],
    );
    let marker = "full output saved to: ";
    let rest = grep_out.split_once(marker).unwrap().1;
    let spill_path = rest.split(" — ").next().unwrap().trim();

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(&spill_dir).unwrap().permissions().mode() & 0o777, 0o700);
        assert_eq!(std::fs::metadata(spill_path).unwrap().permissions().mode() & 0o777, 0o600);
    }

    // Jailed `read_file` can inspect the registered spill file for omitted middle lines.
    let followup = ok(&rd, json!({"file_path": spill_path, "offset": 150, "limit": 30})).await;
    assert!(followup.contains("line=0160"), "followup={followup}");
    assert!(spill_path.contains("-fs-"), "expected disambiguated fs spill filename: {spill_path}");

    // `LocalFsBackend::read_file(..., limit=500)` on a 2,500-line file paginates cleanly without spilling.
    let big_file = root.join("big_2500.txt");
    let big_body: String = (1..=2500).map(|i| format!("row-{i:04}\n")).collect();
    std::fs::write(&big_file, big_body).unwrap();
    let unused_spill = tmp.path().join("unused_spills");
    let rd_local = tb(&Fs::in_dir(&root).with_spill_dir(&unused_spill).tools(), "read_file");
    let page = ok(&rd_local, json!({"file_path": "big_2500.txt", "offset": 1, "limit": 500})).await;
    has(
        &page,
        &["row-0001", "row-0500", "showing lines 1..500, total_lines=2500, next_offset=501"],
        &["head+tail truncated:", "full output saved to:"],
    );
    assert!(!unused_spill.exists(), "paginated local read_file must not create spill files");

    // Grep output around 15 KiB (> 12 KiB threshold, < old 50 KiB) spills cleanly and supports read_file.
    let med_dir = root.join("med_spill");
    std::fs::create_dir_all(&med_dir).unwrap();
    let mut med_body = String::new();
    for i in 0..300 {
        med_body.push_str(&format!("MED_SPILL_KEY row={i:04} payload={}\n", "z".repeat(32)));
    }
    std::fs::write(med_dir.join("med.txt"), &med_body).unwrap();
    let med_grep = ok(&gr, json!({"pattern": "MED_SPILL_KEY", "path": "med_spill", "limit": 500})).await;
    assert!(med_grep.len() <= MAX_TOOL_OUTPUT_BYTES);
    has(
        &med_grep,
        &["row=0000", "row=0299", "head+tail truncated:", "full output saved to:"],
        &["row=0150"],
    );
}

#[tokio::test] // allow_core_test
async fn fs_tools_supports_pluggable_read_operations_backend_and_would_refuse() {
    struct MockRemoteFs {
        calls: Arc<std::sync::Mutex<Vec<String>>>,
    }

    #[async_trait::async_trait]
    impl ReadOperations for MockRemoteFs {
        async fn read_file(&self, req: ReadFileRequest) -> Result<Output, String> {
            self.calls.lock().unwrap().push(format!("read:{}", req.file_path));
            if req.file_path == "huge.log" {
                let mut text = String::from("HEAD_LINE\n");
                for i in 0..2300 {
                    text.push_str(&format!("mid-{i:04}\n"));
                }
                text.push_str("TAIL_LINE\n");
                return Ok(Output::text(text));
            }
            Ok(Output::text(format!("remote-content:{}", req.resolved_path.display())))
        }

        async fn edit_file(&self, req: EditFileRequest) -> Result<String, String> {
            self.calls.lock().unwrap().push(format!("edit:{}", req.file_path));
            Ok(format!("remote-edited:{}", req.file_path))
        }

        async fn glob(&self, req: GlobRequest) -> Result<String, String> {
            self.calls.lock().unwrap().push(format!("glob:{}", req.pattern));
            Ok("remote/a.rs\nremote/b.rs".into())
        }

        async fn grep(&self, req: GrepRequest) -> Result<String, String> {
            self.calls.lock().unwrap().push(format!("grep:{}", req.pattern));
            Ok("remote/a.rs:1:hit".into())
        }

        async fn would_refuse(&self, call: &ToolCall) -> FsDryRunRefusal {
            if call.args.get("file_path").and_then(Value::as_str) == Some("readonly.lock") {
                FsDryRunRefusal {
                    refused: true,
                    checks: vec!["remote_lock".into()],
                    reasons: vec!["remote lock file is immutable".into()],
                    door: Some(fs_tool_door(&call.name)),
                }
            } else {
                FsDryRunRefusal::default()
            }
        }
    }

    let tmp = tempfile::tempdir().unwrap();
    let ws = tmp.path().join("ws");
    std::fs::create_dir_all(&ws).unwrap();
    let outside = tmp.path().join("outside_secret.txt");
    std::fs::write(&outside, b"top-secret\n").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&outside, ws.join("escape.txt")).unwrap();
    let spill_dir = tmp.path().join("spills");
    let calls = Arc::new(std::sync::Mutex::new(Vec::new()));
    let fs = Fs::in_dir(&ws)
        .with_spill_dir(&spill_dir)
        .with_backend(Arc::new(MockRemoteFs { calls: calls.clone() }));
    let ts = fs.tools();
    assert_eq!(
        ts.iter().map(|t| t.name.as_str()).collect::<Vec<_>>(),
        ["read_file", "edit_file", "glob", "grep"]
    );
    let (rd, ed, gl, gr) = (tb(&ts, "read_file"), tb(&ts, "edit_file"), tb(&ts, "glob"), tb(&ts, "grep"));

    // Dry-run `would_refuse` catches jail escapes, credentials, invalid EditMode, and ToolPolicy with 0 backend calls.
    let escape_call = ToolCall {
        id: "1".into(),
        name: "read_file".into(),
        args: json!({"file_path": "../secret"}),
        signature: None,
    };
    assert!(fs.would_refuse(&escape_call).refused);
    let cred_call = ToolCall {
        id: "2".into(),
        name: "edit_file".into(),
        args: json!({"file_path": ".env", "new_string": "X=1"}),
        signature: None,
    };
    assert!(fs.would_refuse(&cred_call).refused);
    let bad_edit = ToolCall {
        id: "3".into(),
        name: "edit_file".into(),
        args: json!({"file_path": "ok.txt", "mode": "create", "old_string": "x", "new_string": "y"}),
        signature: None,
    };
    assert!(fs.would_refuse(&bad_edit).refused);

    let policy = DenyToolAuthorizer(vec!["edit_file".into()]);
    let policy_call = ToolCall {
        id: "4".into(),
        name: "edit_file".into(),
        args: json!({"file_path": "ok.txt", "new_string": "hello"}),
        signature: None,
    };
    let pol_res = would_refuse_fs_tool_call(&policy_call, Some(&policy), None, Some(&fs)).await;
    assert!(pol_res.refused);
    assert!(pol_res.checks.contains(&"tool_policy".to_string()));

    let remote_refusal = would_refuse_fs_tool_call(
        &ToolCall {
            id: "5".into(),
            name: "edit_file".into(),
            args: json!({"file_path": "readonly.lock", "new_string": "x"}),
            signature: None,
        },
        None,
        None,
        Some(&fs),
    )
    .await;
    assert!(remote_refusal.refused);
    assert!(remote_refusal.reasons.iter().any(|r| r.contains("immutable")));

    // SafeFs + backend.would_refuse block traversal, symlink escapes, credentials, and immutable files before reaching backend.
    let mut ctx = safe_ctx(&fs);
    ctx_err(&mut ctx, "read_file", json!({"file_path": "../secret"}), "escapes").await;
    #[cfg(unix)]
    {
        let sym_call = ToolCall {
            id: "6".into(),
            name: "read_file".into(),
            args: json!({"file_path": "escape.txt"}),
            signature: None,
        };
        assert!(fs.would_refuse(&sym_call).refused);
        ctx_err(&mut ctx, "read_file", json!({"file_path": "escape.txt"}), "escapes").await;
    }
    ctx_err(&mut ctx, "edit_file", json!({"file_path": ".env", "new_string": "X=1"}), "sensitive env file").await;
    ctx_err(&mut ctx, "edit_file", json!({"file_path": "readonly.lock", "new_string": "x"}), "immutable").await;
    assert!(calls.lock().unwrap().is_empty());

    // Valid calls delegate to `ReadOperations` and enforce HeadTail + spillover on oversized responses.
    let ok_read = ok(&rd, json!({"file_path": "virtual.txt"})).await;
    assert!(ok_read.contains("remote-content:"));
    let huge_read = ok(&rd, json!({"file_path": "huge.log"})).await;
    assert!(huge_read.len() <= MAX_TOOL_OUTPUT_BYTES);
    has(
        &huge_read,
        &["HEAD_LINE", "TAIL_LINE", "head+tail truncated:", "full output saved to:"],
        &["mid-1150"],
    );
    assert_eq!(ok(&ed, json!({"file_path": "a.txt", "new_string": "hi"})).await, "remote-edited:a.txt");
    assert_eq!(ok(&gl, pq("*.rs", None)).await, "remote/a.rs\nremote/b.rs");
    assert_eq!(ok(&gr, json!({"pattern": "hit"})).await, "remote/a.rs:1:hit");
    assert_eq!(calls.lock().unwrap().len(), 5);
}

#[tokio::test]
async fn r1_p1_startup_disabled_safe_fs_hot_reload_to_enabled_dispatches_events() {
    use impromptu_core::contracts::event_pattern_matches as event_matches_pattern;
    use impromptu_core::plugin::{
        CallbackMode, ConfigReloadParams, ConfigReloadResult, EventHandleResult, EventParams,
        GroupConfigEntry, HelloParams, HelloReply, ShutdownParams, METHOD_CONFIG_RELOAD,
        METHOD_EVENT_HANDLE, METHOD_PLUGIN_HELLO, METHOD_PLUGIN_SHUTDOWN,
    };
    use impromptu_core::rpc::{RpcPeer, RpcRegistry};
    use impromptu_core::{Context, Event, Func, Input, Output};
    use impromptu_fs::{builtin_plugin_spec, RPC_VERSION};
    use std::collections::BTreeMap;

    let tmp = tempfile::tempdir().unwrap();
    let jail = tmp.path().join("jail");
    let outside = tmp.path().join("outside");
    std::fs::create_dir_all(&jail).unwrap();
    std::fs::create_dir_all(&outside).unwrap();

    let cfg_path = tmp.path().join("config.toml");
    std::fs::write(
        &cfg_path,
        "[plugins.fs]\ngrant_manifest = true\n\n[plugins.safe_fs]\nenabled = false\n",
    )
    .unwrap();

    let spec = builtin_plugin_spec(&Fs::default(), Some(&cfg_path))
        .expect("build fs spec with startup-disabled safe_fs");
    assert_eq!(
        spec.group_configs.get("safe_fs").map(|g| g.enabled),
        Some(false)
    );
    let (prog, args) = spec.cmd.split_first().expect("non-empty impromptu-fs cmd");
    let mut cmd = tokio::process::Command::new(prog);
    cmd.args(args)
        .current_dir(tmp.path())
        .envs(&spec.env)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true);
    let mut child = cmd.spawn().expect("spawn impromptu-fs binary");
    let stdin = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    let peer = Arc::new(RpcPeer::spawn(
        tokio::io::BufReader::new(stdout),
        stdin,
        RpcRegistry::default(),
    ));

    let _hello: HelloReply = peer
        .call_typed(
            METHOD_PLUGIN_HELLO,
            &HelloParams {
                rpc_version: RPC_VERSION,
                config: spec.config.clone(),
                host: spec.host.clone(),
                group_configs: spec.group_configs.clone(),
                ..Default::default()
            },
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .expect("handshake OOP fs with startup-disabled safe_fs");

    let mut ctx = Context::new();
    for cb in spec
        .callbacks
        .iter()
        .filter(|cb| cb.mode != CallbackMode::Observe)
    {
        let peer = Arc::clone(&peer);
        let pat = cb.pattern.clone();
        let fname = format!("oop.{}.on.{pat}", spec.name);
        ctx.func(
            Func::on(fname, [pat], move |inp, _| {
                let peer = Arc::clone(&peer);
                async move {
                    let res: EventHandleResult = peer
                        .call_typed(
                            METHOD_EVENT_HANDLE,
                            &EventParams {
                                kind: inp.event.kind,
                                turn: inp.seq,
                                payload: inp.event.payload,
                                state: None,
                                state_meta: None,
                            },
                            Some(Duration::from_secs(5)),
                            None,
                        )
                        .await
                        .map_err(|e| e.message)?;
                    Ok(Output {
                        state_patch: res.state_patch,
                        ..Default::default()
                    })
                }
            })
            .with_priority(cb.priority),
        );
    }

    let fire_tool_call = |ctx: &Context, path: &std::path::Path| {
        let funcs: Vec<_> = ctx
            .funcs
            .iter()
            .filter(|f| f.on.iter().any(|p| event_matches_pattern(p, "tool.call")))
            .cloned()
            .collect();
        let ev = Event::new(
            "tool.call",
            json!({
                "id": "c1",
                "name": "edit_file",
                "args": { "file_path": path.to_string_lossy(), "new_string": "x" }
            }),
        );
        async move {
            for f in funcs {
                f.invoke(Input::new(f.name.clone(), ev.clone(), 1), None).await?;
            }
            Ok::<(), String>(())
        }
    };

    let outside_file = outside.join("escaped.txt");
    // Startup: `safe_fs` disabled -> zero policy veto on `tool.call`.
    fire_tool_call(&ctx, &outside_file)
        .await
        .expect("startup-disabled safe_fs must not veto tool.call");

    // Hot-reload `safe_fs` from `false -> true` with `jail_roots = [jail]` -> live `Context`
    // MUST immediately dispatch `tool.call` to the hot-enabled `safe_fs` handler and veto!
    let mut next_groups = BTreeMap::new();
    next_groups.insert(
        "fs".to_string(),
        GroupConfigEntry { enabled: true, config: json!({}) },
    );
    next_groups.insert(
        "safe_fs".to_string(),
        GroupConfigEntry {
            enabled: true,
            config: json!({ "jail_roots": [jail.to_string_lossy()] }),
        },
    );
    let reload: ConfigReloadResult = peer
        .call_typed(
            METHOD_CONFIG_RELOAD,
            &ConfigReloadParams {
                config: json!({}),
                group_configs: next_groups,
            },
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .expect("reload_plugin false -> true");
    assert!(reload.active_groups.iter().any(|g| g == "safe_fs"));

    let err = fire_tool_call(&ctx, &outside_file)
        .await
        .expect_err("hot-enabled safe_fs MUST dispatch tool.call and veto out-of-jail write");
    assert!(
        err.contains("SafeFs") || err.contains("jail") || err.contains("escapes root"),
        "unexpected veto: {err}"
    );
    // And in-jail path (including multi-level non-existent subdir) passes.
    fire_tool_call(&ctx, &jail.join("sub/ok.txt"))
        .await
        .expect("in-jail write allowed after hot-enable");

    drop(ctx);
    let _ = peer
        .notify(
            METHOD_PLUGIN_SHUTDOWN,
            serde_json::to_value(ShutdownParams::default()).unwrap(),
        )
        .await;
    let _ = tokio::time::timeout(Duration::from_secs(2), child.wait()).await;
    let _ = child.kill().await;
}

#[test]
fn fs_watch_config_errors_on_malformed_json_and_toml_while_allowing_missing_file() {
    let err = FsWatchConfig::parse_watch_paths_env("[broken")
        .expect_err("malformed JSON array in IMP_FS_WATCH_PATHS must return an error");
    assert!(err.contains("IMP_FS_WATCH_PATHS"), "unexpected error: {err}");

    assert_eq!(
        FsWatchConfig::parse_watch_paths_env(r#"["/tmp/a", "/tmp/b"]"#).unwrap(),
        vec!["/tmp/a".to_string(), "/tmp/b".to_string()]
    );
    assert_eq!(
        FsWatchConfig::parse_watch_paths_env("/tmp/a, /tmp/b").unwrap(),
        vec!["/tmp/a".to_string(), "/tmp/b".to_string()]
    );

    let tmp = tempfile::tempdir().unwrap();
    let missing_cfg = tmp.path().join("missing.toml");
    let def = FsWatchConfig::try_from_env_and_config(Some(&missing_cfg)).unwrap();
    assert!(def.watch_paths.is_empty());

    let malformed_cfg = tmp.path().join("bad.toml");
    std::fs::write(&malformed_cfg, "[fs]\nwatch_paths = \"not-an-array\"\n").unwrap();
    let toml_err = FsWatchConfig::try_from_env_and_config(Some(&malformed_cfg)).unwrap_err();
    assert!(toml_err.contains("[fs]"), "unexpected error: {toml_err}");
    assert!(FsWatchConfig::from_env_and_config(Some(&malformed_cfg)).watch_paths.is_empty());

    let valid_cfg = tmp.path().join("ok.toml");
    std::fs::write(&valid_cfg, "[fs]\nwatch_paths = [\"/tmp/watch\"]\nhot_reload = true\n").unwrap();
    let parsed = FsWatchConfig::try_from_env_and_config(Some(&valid_cfg)).unwrap();
    assert_eq!(parsed.watch_paths, vec!["/tmp/watch".to_string()]);
    assert!(parsed.hot_reload);
}

#[test]
fn safe_fs_resolve_jailed_path_preserves_fail_closed_root_and_symlink_confinement() {
    let tmp = tempfile::tempdir().unwrap();
    let jail = tmp.path().join("jail");
    let outside = tmp.path().join("outside");
    std::fs::create_dir_all(jail.join("sub")).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("secret.txt"), "top-secret").unwrap();
    let canon_jail = std::fs::canonicalize(&jail).unwrap();

    let policy = SafeFs::in_dir(&jail);
    assert!(policy.resolve_jailed_path("../outside/secret.txt", false).is_err());
    assert!(policy.resolve_jailed_path("sub/../../outside/secret.txt", false).is_err());
    assert!(policy.resolve_jailed_path("missing/../ok.txt", false).is_err());
    assert!(
        policy
            .resolve_jailed_path(&outside.join("secret.txt").to_string_lossy(), false)
            .is_err()
    );
    assert_eq!(
        policy.resolve_jailed_path("sub/../nested/new.txt", false).unwrap(),
        canon_jail.join("nested/new.txt")
    );

    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&outside, jail.join("escape")).unwrap();
        assert!(policy.resolve_jailed_path("escape/secret.txt", false).is_err());
        assert!(policy.resolve_jailed_path("escape/created.txt", false).is_err());

        let alias = tmp.path().join("jail_symlink");
        std::os::unix::fs::symlink(&jail, &alias).unwrap();
        let alias_policy = SafeFs::in_dir(&alias);
        assert_eq!(
            alias_policy
                .resolve_jailed_path(&alias.join("sub/ok.txt").to_string_lossy(), false)
                .unwrap(),
            canon_jail.join("sub/ok.txt")
        );
        assert!(
            alias_policy
                .resolve_jailed_path(&alias.join("../outside/secret.txt").to_string_lossy(), false)
                .is_err()
        );
    }
}
