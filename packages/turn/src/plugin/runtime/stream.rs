use impromptu_core::plugin::PreparedSpec;
use super::super::{SkillDecl, DEFAULT_SKILL_READ_TIMEOUT_MS};
use crate::{
    inp, matches_event, Context, ContextTurnExt, EventQueue, Func, FuncToolExt, Output,
    OutputTurnExt, StateFn, StatePatch, StreamChunk,
};
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Mutex as AsyncMutex;

const BUNDLED_SKILLS_KEY: &str = "skills.bundled";
const OOP_COALESCE_INTERVAL: Duration = Duration::from_millis(16);
const OOP_COALESCE_MAX_BYTES: usize = 4096;

/// Delivers stream chunks immediately to in-process callbacks while coalescing
/// consecutive same-kind chunks for OOP observers (`16 ms` / `\n` / `4 KiB` / stream end).
pub async fn drain_model_stream(
    cbs: &[Func],
    mut rx: tokio::sync::mpsc::UnboundedReceiver<StreamChunk>,
    num: u64,
    step: u64,
    snap: &Arc<Context>,
    st: &Option<StateFn>,
    q: &EventQueue,
) -> Vec<(String, Output)> {
    let mut outs = Vec::new();
    let inproc: Vec<_> = cbs.iter().filter(|f| !f.stream_coalesce()).cloned().collect();
    let oop: Vec<_> = cbs.iter().filter(|f| f.stream_coalesce()).cloned().collect();
    let mut pending: Option<(&'static str, String, tokio::time::Instant)> = None;

    struct StreamCtx<'a> {
        turn: u64,
        step: u64,
        snap: &'a Arc<Context>,
        st: &'a Option<StateFn>,
        q: &'a EventQueue,
    }
    let sctx = StreamCtx { turn: num, step, snap, st, q };

    async fn dispatch_to(
        list: &[Func],
        ek: &'static str,
        txt: String,
        sc: &StreamCtx<'_>,
        outs: &mut Vec<(String, Output)>,
    ) {
        let pl = json!({"turn": sc.turn, "step": sc.step, "text": txt});
        for f in list.iter().filter(|f| matches_event(&f.on, ek)) {
            let i = inp(&f.name, ek, sc.turn, pl.clone(), sc.snap.clone());
            if let Ok(mut o) = f.invoke(i, sc.st.clone()).await {
                o.emit.drain(..).for_each(|e| sc.q.push(e));
                outs.push((f.name.clone(), o));
            }
        }
    }

    loop {
        let next = match pending.as_ref() {
            Some((_, _, deadline)) => {
                let dl = *deadline;
                tokio::select! {
                    biased;
                    msg = rx.recv() => Some(msg),
                    _ = tokio::time::sleep_until(dl) => None,
                }
            }
            None => Some(rx.recv().await),
        };
        match next {
            None => {
                if let Some((ek, txt, _)) = pending.take() {
                    dispatch_to(&oop, ek, txt, &sctx, &mut outs).await;
                }
            }
            Some(None) => {
                if let Some((ek, txt, _)) = pending.take() {
                    dispatch_to(&oop, ek, txt, &sctx, &mut outs).await;
                }
                break;
            }
            Some(Some(c)) => {
                let (ek, txt) = match c {
                    StreamChunk::Thought(s) => ("model.thought", s),
                    StreamChunk::Text(s) => ("model.chunk", s),
                };
                if !inproc.is_empty() {
                    dispatch_to(&inproc, ek, txt.clone(), &sctx, &mut outs).await;
                }
                if !oop.is_empty() {
                    if pending.as_ref().is_some_and(|(pk, _, _)| *pk != ek) {
                        if let Some((pk, buf, _)) = pending.take() {
                            dispatch_to(&oop, pk, buf, &sctx, &mut outs).await;
                        }
                    }
                    let has_nl = txt.contains('\n');
                    let (_, buf, dl) = pending.get_or_insert_with(|| {
                        (ek, String::new(), tokio::time::Instant::now() + OOP_COALESCE_INTERVAL)
                    });
                    buf.push_str(&txt);
                    if has_nl
                        || buf.len() >= OOP_COALESCE_MAX_BYTES
                        || tokio::time::Instant::now() >= *dl
                    {
                        if let Some((pk, buf, _)) = pending.take() {
                            dispatch_to(&oop, pk, buf, &sctx, &mut outs).await;
                        }
                    }
                }
            }
        }
    }
    outs
}

pub(crate) fn inject_bundled_skills(ctx: &mut Context, paths: &[PathBuf], decls: &[SkillDecl]) {
    if paths.is_empty() && decls.is_empty() {
        return;
    }
    let mut entry = ctx
        .plugin_state_get(BUNDLED_SKILLS_KEY)
        .as_ref()
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let mut path_strs: Vec<String> = entry
        .get("paths")
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(Value::as_str).map(str::to_string).collect())
        .unwrap_or_default();
    for p in paths {
        let s = p.to_string_lossy().to_string();
        if !path_strs.contains(&s) {
            path_strs.push(s);
        }
    }
    if !path_strs.is_empty() {
        entry.insert("paths".into(), json!(path_strs));
    }
    if !decls.is_empty() {
        let mut items = entry
            .get("skills")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        for d in decls {
            items.push(json!({
                "name": d.name,
                "description": d.description,
                "body": d.body,
                "path": d.path.as_deref().unwrap_or(""),
                "tags": d.tags,
                "lazy": d.body.is_none() && d.path.is_none(),
            }));
        }
        entry.insert("skills".into(), Value::Array(items));
    }
    ctx.plugin_state_insert(BUNDLED_SKILLS_KEY, Value::Object(entry));
}

pub(crate) fn extend_state_array<T: Serialize>(
    ctx: &mut Context,
    key: &str,
    items: &[T],
) -> Result<(), String> {
    if items.is_empty() {
        return Ok(());
    }
    let mut arr = ctx
        .plugin_state_get(key)
        .as_ref()
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    for item in items {
        arr.push(serde_json::to_value(item).map_err(|e| e.to_string())?);
    }
    ctx.plugin_state_insert(key, Value::Array(arr));
    Ok(())
}

pub(crate) fn register_lazy_skill_hook(ctx: &mut Context, p: &PreparedSpec) {
    let lazy: Vec<SkillDecl> =
        p.skills.iter().filter(|s| s.body.is_none() && s.path.is_none()).cloned().collect();
    if lazy.is_empty() {
        return;
    }
    let Some(handle) = p.handle.clone() else {
        return;
    };
    let cache: Arc<AsyncMutex<BTreeMap<String, String>>> = Default::default();
    let fname = format!("oop.{}.skills", p.spec.name);
    let allow_sub = p.spec.allow_in_subagent;
    ctx.func(
        Func::on(fname, ["turn.start"], move |inp, state| {
            let (lazy, handle, cache) = (lazy.clone(), handle.clone(), cache.clone());
            async move {
                if !allow_sub && inp.ctx().is_some_and(|c| c.trusted().contains_key("spawn_id")) {
                    return Ok(Output::default());
                }
                let mut fetched = BTreeMap::new();
                for s in &lazy {
                    if let Some(cached) = cache.lock().await.get(&s.name).cloned() {
                        fetched.insert(s.name.clone(), cached);
                        continue;
                    }
                    let cancel = inp.ctx().map(|c| &c.cancel);
                    let res = handle
                        .request::<Value, Value>(
                            "skill/read",
                            &json!({ "name": &s.name }),
                            Duration::from_millis(DEFAULT_SKILL_READ_TIMEOUT_MS),
                            cancel,
                        )
                        .await
                        .ok()
                        .and_then(|v| v.get("body").and_then(Value::as_str).map(str::to_string))
                        .ok_or(());
                    if let Ok(body) = res {
                        cache.lock().await.insert(s.name.clone(), body.clone());
                        fetched.insert(s.name.clone(), body);
                    }
                }
                if fetched.is_empty() {
                    return Ok(Output::default());
                }
                let Some(mut bundled) =
                    impromptu_core::state_get(&state, BUNDLED_SKILLS_KEY).await?
                else {
                    return Ok(Output::default());
                };
                if let Some(arr) = bundled.get_mut("skills").and_then(Value::as_array_mut) {
                    for item in arr.iter_mut() {
                        if let Some(name) = item["name"].as_str() {
                            if let Some(body) = fetched.get(name) {
                                item["body"] = json!(body);
                            }
                        }
                    }
                }
                Ok(Output::default().with_patch(StatePatch {
                    plugin_state_patch: BTreeMap::from([(BUNDLED_SKILLS_KEY.into(), bundled)]),
                    ..Default::default()
                }))
            }
        })
        .with_priority(-5),
    );
}
