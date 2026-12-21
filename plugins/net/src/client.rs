//! Outbound `core::emit` `Func` handlers (`http`, `https`, `unix`), `emit_event` tool,
//! `[net-events]` config, and `unix://` / `http(s)://` `core::rpc` transport.

use crate::contract::NetPluginConfig;
use impromptu_core::config::config_path;
use impromptu_core::emit::{EmitRouter, EmitStatus};
use impromptu_core::plugin::METHOD_EVENT_EMIT;
use impromptu_core::rpc::{Request, Response};
use impromptu_core::{Context, Event, Func, Output};
use impromptu_turn::{
    ContextTurnExt,
    ContextToolExt,
    EventPartsExt,
    FuncToolExt,
    InputTurnExt,
    JsonSchema,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;

pub type NetRes<T> = Result<T, String>;

pub type NetEventsConfig = NetPluginConfig;

/// Loads `[net-events]` / `[net_events]` configuration from an explicit path if it exists.
pub fn load_net_config_from_path(path: Option<&Path>) -> NetRes<NetEventsConfig> {
    let Some(p) = path.filter(|p| p.exists()) else {
        return Ok(Default::default());
    };
    for k in ["net-events", "net_events"] {
        let c = impromptu_core::config::try_load_config_section::<NetEventsConfig>(p, k)?;
        if c != Default::default() {
            c.validate()?;
            return Ok(c);
        }
    }
    Ok(Default::default())
}

pub fn load_net_config(ctx: &Context) -> NetEventsConfig {
    let p = config_path(&ctx.trusted());
    match load_net_config_from_path(p.as_deref()) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("[net-events] config load error: {e}");
            Default::default()
        }
    }
}

/// Returns `true` when `[net-events]` configures an HTTP or Unix ingress listener.
pub fn has_ingress(cfg: &NetEventsConfig) -> bool {
    trimmed(cfg.http_listen.as_deref()).is_some() || trimmed(cfg.unix_listen.as_deref()).is_some()
}

pub fn trimmed(s: Option<&str>) -> Option<&str> {
    s.map(str::trim).filter(|s| !s.is_empty())
}

pub fn parse_priority(v: &Value) -> i32 {
    match v {
        Value::Number(n) => n
            .as_i64()
            .unwrap_or(0)
            .clamp(i32::MIN as i64, i32::MAX as i64) as i32,
        Value::Bool(true) => 1,
        _ => 0,
    }
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct EmitEventArgs {
    #[serde(default)]
    target: Option<String>,
    #[serde(default)]
    targets: Vec<String>,
    kind: String,
    #[serde(default)]
    payload: Value,
    #[serde(default)]
    priority: Value,
    #[serde(default)]
    delay_ms: Option<u64>,
}

fn emit_status_str(status: EmitStatus) -> &'static str {
    match status {
        EmitStatus::Queued => "queued",
        EmitStatus::Sent => "sent",
        EmitStatus::Scheduled => "scheduled",
    }
}

pub fn emit_event_tool(router: &Arc<EmitRouter>) -> Func {
    let router = router.clone();
    let desc = "Emit an event to self (optionally delayed by delay_ms) or to registered target URIs (e.g. agent://, unix://, http(s)://, peer://).";
    Func::tool_typed::<EmitEventArgs, _, _>("emit_event", desc, move |a, inp| {
        let router = router.clone();
        async move {
            let ev = Event::new(a.kind, a.payload).with_priority(parse_priority(&a.priority));
            let mut explicit: Vec<String> = a
                .targets
                .into_iter()
                .map(|t| t.trim().to_string())
                .filter(|t| !t.is_empty())
                .collect();
            if let Some(t) = trimmed(a.target.as_deref()) {
                if !explicit.iter().any(|x| x == t) {
                    explicit.push(t.to_string());
                }
            }
            let target_refs: Vec<&str> = explicit.iter().map(String::as_str).collect();
            let targets = (!target_refs.is_empty()).then_some(target_refs.as_slice());
            let state = inp
                .ctx
                .as_ref()
                .and_then(|c| c.state_fn());
            let receipts = if let Some(ms) = a.delay_ms.filter(|&d| d > 0) {
                router
                    .emit_delayed(ev, targets, Duration::from_millis(ms), inp.turn(), state, inp.ctx)
                    .await?
            } else {
                router
                    .emit(ev, targets, inp.turn(), state, inp.ctx)
                    .await?
            };
            let first = receipts.first();
            let status = first.map(|r| emit_status_str(r.status)).unwrap_or("queued");
            let target = first.map(|r| r.target.as_str()).unwrap_or("self");
            let mut out = json!({"status": status, "target": target});
            if receipts.len() > 1 {
                out["receipts"] = json!(receipts);
            }
            if let Some(ms) = a.delay_ms.filter(|&d| d > 0) {
                out["delay_ms"] = json!(ms);
            }
            Ok(Output::text(out.to_string()))
        }
    })
}

/// Pre-flights `net.request.before` synchronously against any matching handlers on `inp.ctx`
/// (including `SafeNet` in-proc or OOP) before performing an outbound HTTP/webhook request.
async fn preflight_net_request(
    inp: &impromptu_core::Input,
    scheme: &str,
    target: &str,
    event_kind: &str,
) -> NetRes<()> {
    let Some(ctx) = inp.ctx.as_ref() else {
        return Ok(());
    };
    let ev = Event::new(
        crate::policy::EVENT_NET_REQUEST_BEFORE,
        json!({ "url": target, "target": target, "scheme": scheme, "kind": event_kind }),
    );
    let mut matching: Vec<&Func> = ctx
        .funcs
        .iter()
        .filter(|f| {
            !f.on.is_empty()
                && impromptu_core::matches_event(&f.on, &ev.kind)
        })
        .collect();
    matching.sort_by_key(|f| f.priority);
    let state = ctx.state_fn();
    for func in matching {
        let sub_inp =
            impromptu_core::Input::new(func.name.clone(), ev.clone(), inp.seq).with_ctx(ctx.clone());
        func.invoke(sub_inp, state.clone()).await?;
    }
    Ok(())
}

/// Normalizes and validates an outbound network URI (`http://`, `https://`, `webhook://`, or
/// `unix://`) at the `EmitRouter` boundary, rejecting bare scheme names, empty authorities/paths,
/// and control/whitespace characters.
fn normalize_net_emit_target(expected_scheme: &str, raw: &str) -> NetRes<String> {
    let trimmed = raw.trim();
    let Some((scheme, rest)) = trimmed.split_once("://") else {
        return Err(format!(
            "invalid {expected_scheme}:// target '{trimmed}': missing '://'"
        ));
    };
    if !scheme.eq_ignore_ascii_case(expected_scheme) {
        return Err(format!(
            "invalid {expected_scheme}:// target '{trimmed}': mismatched scheme '{scheme}'"
        ));
    }
    if trimmed.bytes().any(|b| b.is_ascii_control() || b.is_ascii_whitespace()) {
        return Err(format!(
            "invalid {expected_scheme}:// target '{trimmed}': must not contain whitespace or control characters"
        ));
    }
    if expected_scheme == "unix" {
        if rest.is_empty() || rest.starts_with('-') {
            return Err("unix:// target path must not be empty or start with '-'".into());
        }
        return Ok(format!("unix://{rest}"));
    }
    let wire_scheme = if expected_scheme == "webhook" { "https" } else { expected_scheme };
    let wire = format!("{wire_scheme}://{rest}");
    let parsed = reqwest::Url::parse(&wire)
        .map_err(|e| format!("invalid {expected_scheme}:// target '{trimmed}': {e}"))?;
    if parsed.host_str().is_none_or(|h| h.trim().is_empty()) {
        return Err(format!(
            "invalid {expected_scheme}:// target '{trimmed}': missing host"
        ));
    }
    Ok(wire)
}

/// Registers `Func`-backed `unix://`, `http(s)://`, and `webhook://` outbound emit handlers onto
/// `ctx.on_emit(...)`. Outbound HTTP/webhook sends validate the target URI and emit
/// `net.request.before` (enforcing `SafeNet` host/SSRF policy when installed) before connecting.
pub fn register_emit_handlers(ctx: &mut Context, cfg: &NetEventsConfig) {
    let to = Duration::from_secs(cfg.timeout_secs.unwrap_or(10).max(1));
    let def = trimmed(cfg.outbound_bearer_token.as_deref()).map(String::from);
    for scheme in ["unix", "http", "https", "webhook"] {
        let tk = def.clone();
        ctx.on_emit(scheme, move |inp, _| {
            let tk = tk.clone();
            async move {
                let wire_target = normalize_net_emit_target(scheme, &inp.name)?;
                if scheme != "unix" {
                    preflight_net_request(&inp, scheme, &wire_target, &inp.event.kind).await?;
                }
                send_ev(&wire_target, &inp.event, tk.as_deref(), to).await?;
                Ok(Output::default())
            }
        });
    }
}

/// Registers outbound `unix://`/`http(s)://` `Func`-backed `core::emit` handlers and optionally
/// `emit_event` on `ctx`.
pub fn wire_client(ctx: &mut Context, cfg: &NetEventsConfig, emit_tool: bool) {
    register_emit_handlers(ctx, cfg);
    if cfg.emit_tool || emit_tool {
        ctx.tool(emit_event_tool(ctx.emit_router()));
    }
}

async fn post_json<T: Serialize>(
    t: &str,
    p: &str,
    tk: Option<&str>,
    body: &T,
    to: Duration,
) -> NetRes<(u16, String)> {
    let url = if t.split_once("://").is_some_and(|(_, r)| r.contains('/')) {
        t.into()
    } else {
        format!("{t}{p}")
    };
    let mut req = reqwest::Client::new().post(&url).timeout(to).json(body);
    if let Some(tok) = tk {
        req = req.bearer_auth(tok);
    }
    let resp = req.send().await.map_err(|e| e.to_string())?;
    Ok((
        resp.status().as_u16(),
        resp.text().await.map_err(|e| e.to_string())?,
    ))
}

async fn unix_rpc(
    p: &Path,
    method: &str,
    mut params: Value,
    tk: Option<&str>,
    to: Duration,
) -> NetRes<Response> {
    if p.as_os_str().is_empty() {
        return Err("unix:// target path must not be empty".into());
    }
    if let Some(t) = tk {
        if let Some(obj) = params.as_object_mut() {
            obj.insert("token".into(), json!(t));
        }
    }
    let req = Request::call(1u64, method, params);
    let line = serde_json::to_string(&req).map_err(|e| e.to_string())?;
    let raw = tokio::time::timeout(to, async move {
        let mut s = UnixStream::connect(p).await.map_err(|e| e.to_string())?;
        s.write_all(format!("{line}\n").as_bytes())
            .await
            .map_err(|e| e.to_string())?;
        let mut r = String::new();
        let _ = BufReader::new(&mut s).read_line(&mut r).await;
        Ok::<String, String>(r.trim().to_string())
    })
    .await
    .map_err(|_| format!("unix:// request to '{}' timed out", p.display()))??;
    if raw.is_empty() {
        return Err("unix:// server closed connection without response".into());
    }
    serde_json::from_str::<Response>(&raw).map_err(|e| {
        format!(
            "invalid core::rpc Response from unix:// '{}': {e}",
            p.display()
        )
    })
}

fn http_err(t: &str, c: u16, b: &str) -> String {
    format!(
        "{} {c} from '{t}': {}",
        if t.starts_with("https://") {
            "HTTPS"
        } else {
            "HTTP"
        },
        b.trim()
    )
}

pub(crate) async fn send_ev(t: &str, ev: &Event, tk: Option<&str>, to: Duration) -> NetRes<()> {
    send_ev_with_targets(t, ev, &[], tk, to).await
}

pub(crate) async fn send_ev_with_targets(
    t: &str,
    ev: &Event,
    targets: &[String],
    tk: Option<&str>,
    to: Duration,
) -> NetRes<()> {
    let mut msg = json!({"kind": ev.kind, "payload": ev.payload, "priority": ev.priority});
    let parts = ev.parts();
    if !parts.is_empty() {
        msg["parts"] = serde_json::to_value(&parts).map_err(|e| e.to_string())?;
    }
    if !targets.is_empty() {
        msg["targets"] = json!(targets);
    }
    if let Some(p) = t.strip_prefix("unix://") {
        let resp = unix_rpc(Path::new(p), METHOD_EVENT_EMIT, msg, tk, to).await?;
        if let Some(err) = resp.error {
            return Err(err.message);
        }
        return Ok(());
    }
    let (c, r) = post_json(t, "/events", tk, &msg, to).await?;
    (200..300)
        .contains(&c)
        .then_some(())
        .ok_or_else(|| http_err(t, c, &r))
}

/// Probes an HTTP endpoint for a 2xx response within `to` using the shared `reqwest` client.
pub async fn probe_http_ok(url: &str, to: Duration) -> bool {
    let Ok(cl) = reqwest::Client::builder().timeout(to).build() else {
        return false;
    };
    cl.get(url)
        .send()
        .await
        .is_ok_and(|r| r.status().is_success())
}
