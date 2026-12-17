use impromptu_host::{ModelReply, TurnState as State};
mod core;
mod resources_and_wire;

pub(super) use crate::common::{reply_calls, reply_text, s_ctx, tc, AsyncModel};
pub(super) use impromptu_core::*;
pub(super) use serde::{Deserialize, Serialize};
pub(super) use serde_json::{json, Value};
pub(super) use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc, Mutex,
};
pub(super) use std::time::Duration;

pub(super) async fn tmo<F: std::future::Future>(s: u64, f: F) -> F::Output {
    tokio::time::timeout(Duration::from_secs(s), f).await.unwrap()
}
pub(super) fn ext(t: &str) -> Event {
    Event::new("external", json!({"source": "u", "text": t}))
}
pub(super) fn r_call(id: &str, name: &str, args: Value) -> Result<ModelReply, String> {
    reply_calls(vec![tc(id, name, args)])
}
pub(super) fn obs_log<T: Send + 'static>(
    ctx: &mut Context,
    n: &str,
    ev: &str,
    f: impl Fn(&Input) -> Option<T> + Send + Sync + 'static,
) -> Arc<Mutex<Vec<T>>> {
    let log = Arc::new(Mutex::new(Vec::new()));
    let lc = log.clone();
    ctx.on(n, [ev], move |i, _| {
        if let Some(v) = f(&i) {
            lc.lock().unwrap().push(v);
        }
        async { Ok(<_>::default()) }
    });
    log
}
pub(super) fn on_c(
    ctx: &mut Context,
    n: &str,
    ev: &str,
    f: impl Fn(Input, Arc<State>) -> Output + Send + Sync + 'static,
) {
    ctx.on(n, [ev], move |i, _| {
        use impromptu_host::InputTurnExt; let st = Arc::new(i.turn_state());
        let o = f(i, st);
        async move { Ok(o) }
    });
}
pub(super) fn spec_t(n: &str) -> Value {
    json!({"name": n, "description": n, "parameters": {"type": "object", "properties": {}}})
}
pub(super) fn j<T: serde::de::DeserializeOwned>(v: Value) -> Result<T, serde_json::Error> {
    serde_json::from_value(v)
}
