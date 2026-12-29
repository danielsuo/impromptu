use impromptu_turn::FuncToolExt;
pub use agent_test_common::{s_ctx as ctx_m, tc, EchoModel, MockModel, MockStep};
pub use impromptu_core::{Context, Event, Func, Input, Output};
pub use impromptu_turn::{JsonSchema, Message, ModelReply, StreamChunk, ToolCall};
pub use impromptu_tape::{
    read_tape_log, reconstruct_branch_from_path, replay, BranchResume, ReplayReport, Tape, TapeNode,
};
pub use serde_json::{json, Value};
pub use std::path::{Path, PathBuf};
pub use std::sync::{Arc, Mutex};
pub use std::time::{Duration, SystemTime};

pub fn td() -> tempfile::TempDir {
    tempfile::tempdir().unwrap()
}
#[cfg(feature = "sqlite")]
pub fn step(c: Vec<(StreamChunk, Duration)>, ms: u64, r: Result<ModelReply, String>) -> MockStep {
    let post_stream_delay = Duration::from_millis(ms);
    MockStep { chunks: c, post_stream_delay, result: Some(r), ..Default::default() }
}
pub fn ok_text(t: &str) -> Result<ModelReply, String> {
    Ok(ModelReply { text: t.into(), ..Default::default() })
}
pub fn tok_r(t: &str, calls: Vec<ToolCall>, ti: u64, to: u64) -> Result<ModelReply, String> {
    Ok(ModelReply {
        text: t.into(),
        calls,
        meta: [("tokens_in".into(), json!(ti)), ("tokens_out".into(), json!(to))]
            .into_iter()
            .collect(),
        ..Default::default()
    })
}
pub fn simple_tool<F, Fut>(name: &str, props: Value, f: F) -> Func
where
    F: Fn(Input) -> Fut + Send + Sync + 'static,
    Fut: std::future::Future<Output = Result<Output, String>> + Send + 'static,
{
    Func::tool(
        json!({"name": name, "description": name, "parameters": {"type": "OBJECT", "properties": props}}),
        f,
    )
}
pub fn echo_tool() -> Func {
    let props = json!({"msg": {"type": "STRING"}});
    simple_tool("ping", props, |i| async move {
        Ok(Output::text(json!({"pong": i.event.payload["msg"]}).to_string()))
    })
}
pub fn send_exts(mut ctx: Context, texts: &[&str], shutdown: bool) -> Context {
    if ctx.run_driver().is_none() {
        impromptu_turn::Turn::default().register(&mut ctx);
    }
    let mut evs: Vec<_> =
        texts.iter().map(|t| Event::new("external", json!({"source": "u", "text": t}))).collect();
    if shutdown {
        evs.push(Event::new("shutdown", Value::Null));
    }
    ctx.source(move |sink, _| {
        let evs = evs.clone();
        async move {
            for e in evs {
                sink.push(e);
            }
        }
    });
    ctx
}
pub fn push_on<T: Send + 'static>(
    ctx: &mut Context,
    _obs: bool,
    name: &str,
    evs: &[&str],
    f: impl Fn(Input) -> T + Send + Sync + 'static,
) -> Arc<Mutex<Vec<T>>> {
    let (out, fc) = (Arc::new(Mutex::new(Vec::new())), Arc::new(f));
    let c = out.clone();
    ctx.on(name, evs.iter().copied(), move |inp, _| {
        let (c, fc) = (c.clone(), fc.clone());
        async move {
            c.lock().unwrap().push(fc(inp));
            Ok(Output::default())
        }
    });
    out
}
pub async fn rec_texts(
    c: Context,
    s: &str,
    txts: &[&str],
) -> (tempfile::TempDir, PathBuf, Context) {
    let (tmp, mut ctx) = (td(), send_exts(c, txts, true));
    let p = Tape::session(tmp.path(), s).run(&mut ctx).await.unwrap();
    (tmp, p, ctx)
}
pub async fn check_replay(ctx: &mut Context, tape: &Path, rerun: Option<&str>) -> ReplayReport {
    if ctx.run_driver().is_none() {
        impromptu_turn::Turn::default().register(ctx);
    }
    let rep = replay(ctx, tape, rerun).await.unwrap();
    assert!(rep.mismatches.is_empty(), "mismatches: {:?}", rep.mismatches);
    assert!(rerun.is_none() || (!rep.reruns.is_empty() && rep.reruns.iter().all(|r| r.matched)));
    rep
}
pub async fn replay_ok(tape: &Path) -> Context {
    let mut ctx = Context::default();
    check_replay(&mut ctx, tape, None).await;
    ctx
}
pub fn recon(p: &Path, id: Option<&str>) -> BranchResume {
    reconstruct_branch_from_path(p, id).unwrap()
}
pub fn write_aged(path: &Path, bytes: impl AsRef<[u8]>, age_secs: u64) {
    let _ = path.parent().map(std::fs::create_dir_all);
    std::fs::write(path, bytes).unwrap();
    if age_secs > 0 {
        backdate_file(path, age_secs);
    }
}
pub fn backdate_file(path: &Path, age_secs: u64) {
    let ts = SystemTime::now() - Duration::from_secs(age_secs);
    std::fs::OpenOptions::new().write(true).open(path).unwrap().set_modified(ts).unwrap();
}
pub fn nodes(p: &Path) -> Vec<TapeNode> {
    read_tape_log(p).unwrap().nodes
}
#[derive(Debug, PartialEq, serde::Deserialize, JsonSchema)]
pub struct VerdictOut {
    pub passed: bool,
    pub score: u32,
}
