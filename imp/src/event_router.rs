//! Thin `core::emit::EmitRouter` bridge, `emit_event` tool, `[net-events]` config, and OOP
//! `impromptu-net` RPC bridge (`net/emit`, `net/probe`, `net/serve`). All `http(s)://` and
//! `unix://` transport & `axum` serving live exclusively in `plugins/net/`.

use impromptu_core::emit::{EmitRouter, EmitStatus};
use impromptu_core::{lock_or_recover, Context, Event, Func, Output};
use impromptu_core::config::{config_path, try_load_config_section};
use impromptu_core::plugin::{load_plugins_from_config, load_plugins_from_roots, resolve_bare_plugin_exe, Capability, CapabilitySet, PluginSpec};
use impromptu_turn::plugin::ExecPlugins;
use impromptu_turn::JsonSchema;
use impromptu_turn::{ContextToolExt, ContextTurnExt, EventPartsExt, FuncToolExt, InputTurnExt};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

pub type NetRes<T> = Result<T, String>;

fn input_to_event(inp: impromptu_core::Input) -> Event {
    inp.event
}

fn emit_status_str(status: EmitStatus) -> &'static str {
    match status {
        EmitStatus::Queued => "queued",
        EmitStatus::Sent => "sent",
        EmitStatus::Scheduled => "scheduled",
    }
}

/// Thin `core::emit::EmitRouter` wrapper preserving `EventRouter::route` / `emit` /
/// `set_max_depth` while propagating custom scheme routes onto `Context::emit_handler`.
#[derive(Clone, Default)]
pub struct EventRouter {
    pub router: Arc<EmitRouter>,
    routes: Arc<Mutex<Vec<(String, Func)>>>,
}

impl EventRouter {
    pub fn inner(&self) -> &Arc<EmitRouter> {
        &self.router
    }

    pub fn set_max_depth(&self, depth: u32) {
        self.router.set_max_depth(depth);
    }

    pub fn route<Fut: Future<Output = NetRes<()>> + Send + 'static>(
        &self,
        scheme: impl Into<String>,
        f: impl Fn(String, Event) -> Fut + Send + Sync + 'static,
    ) {
        let scheme = scheme.into();
        let name = format!("emit.{scheme}");
        let f = Arc::new(f);
        let func = Func::on(name, std::iter::empty::<&str>(), move |inp, _| {
            let f = f.clone();
            async move {
                let target = inp.name.clone();
                let ev = input_to_event(inp);
                f(target, ev).await?;
                Ok(Output::default())
            }
        });
        self.router.register(scheme.clone(), func.clone());
        let mut guard = lock_or_recover(&self.routes);
        guard.retain(|(s, _)| s != &scheme);
        guard.push((scheme, func));
    }

    pub async fn emit(
        &self,
        target: &str,
        ev: Event,
        delay_ms: Option<u64>,
    ) -> NetRes<(&'static str, String)> {
        let trimmed_target = trimmed(Some(target));
        let targets = trimmed_target.map(|t| [t]);
        let tgt_slice = targets.as_ref().map(|a| a.as_slice());
        let receipts = if let Some(ms) = delay_ms.filter(|&d| d > 0) {
            self.router
                .emit_delayed(ev, tgt_slice, Duration::from_millis(ms), 0, None, None)
                .await?
        } else {
            self.router.emit(ev, tgt_slice, 0, None, None).await?
        };
        let first = receipts.into_iter().next().ok_or("empty emit receipts")?;
        Ok((emit_status_str(first.status), first.target))
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct NetEventsConfig {
    pub unix_listen: Option<String>,
    pub http_listen: Option<String>,
    pub bearer_token: Option<String>,
    pub outbound_bearer_token: Option<String>,
    #[serde(alias = "expose_tool")]
    pub emit_tool: bool,
    pub timeout_secs: Option<u64>,
}

pub fn load_net_config_from_path(path: Option<&Path>) -> NetRes<NetEventsConfig> {
    let Some(p) = path.filter(|p| p.exists()) else {
        return Ok(Default::default());
    };
    for k in ["net-events", "net_events"] {
        let c = try_load_config_section::<NetEventsConfig>(p, k)?;
        if c != Default::default() {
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

fn trimmed(s: Option<&str>) -> Option<&str> {
    s.map(str::trim).filter(|s| !s.is_empty())
}

fn parse_priority(v: &Value) -> i32 {
    match v {
        Value::Number(n) => n.as_i64().unwrap_or(0).clamp(i32::MIN as i64, i32::MAX as i64) as i32,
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

pub fn emit_event_tool(router: &Arc<EventRouter>) -> Func {
    let router = router.router.clone();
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
            let state = inp.ctx.as_ref().map(|c| c.state_fn()).unwrap_or_default();
            let receipts = if let Some(ms) = a.delay_ms.filter(|&d| d > 0) {
                router
                    .emit_delayed(
                        ev,
                        targets,
                        Duration::from_millis(ms),
                        inp.turn(),
                        state,
                        inp.ctx,
                    )
                    .await?
            } else {
                router.emit(ev, targets, inp.turn(), state, inp.ctx).await?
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

fn cached_builtin_net_spec() -> Option<PluginSpec> {
    static CACHED: OnceLock<Option<PluginSpec>> = OnceLock::new();
    CACHED
        .get_or_init(|| {
            let roots = crate::default_config::default_oss_plugin_roots();
            load_plugins_from_roots(&roots)
                .ok()
                .and_then(|v| v.into_iter().find(|s| s.name == "net"))
        })
        .clone()
}

/// Returns `true` iff `raw` is an RFC 3986 `http://` or `https://` URL (case-insensitive scheme)
/// with NO userinfo (`@`) whose host is strictly `127.0.0.1`, `localhost`, or `[::1]` (and valid
/// optional numeric port). Rejects userinfo tricks such as `http://127.0.0.1@169.254.169.254/`
/// and backslash authority delimiters such as `http://127.0.0.1\@evil/`.
pub(crate) fn is_exact_loopback_http_url(raw: &str) -> bool {
    let trimmed = raw.trim();
    let Some(colon) = trimmed.find(':') else {
        return false;
    };
    let scheme = &trimmed[..colon];
    if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https") {
        return false;
    }
    let Some(rest) = trimmed[colon + 1..].strip_prefix("//") else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty()
        || authority.contains('@')
        || authority.contains('\\')
        || authority.contains('%')
        || authority.bytes().any(|b| b.is_ascii_whitespace() || b.is_ascii_control())
    {
        return false;
    }
    let (host, bracketed, port_opt) = if let Some(after_open) = authority.strip_prefix('[') {
        let Some((h, after_close)) = after_open.split_once(']') else {
            return false;
        };
        let port = if after_close.is_empty() {
            None
        } else if let Some(p) = after_close.strip_prefix(':') {
            Some(p)
        } else {
            return false;
        };
        (h, true, port)
    } else if let Some((h, p)) = authority.split_once(':') {
        (h, false, Some(p))
    } else {
        (authority, false, None)
    };
    if let Some(p) = port_opt {
        if p.is_empty() || p.parse::<u16>().is_err() {
            return false;
        }
    }
    if bracketed {
        host == "::1"
    } else {
        host == "127.0.0.1" || host.eq_ignore_ascii_case("localhost")
    }
}

fn resolve_net_plugin_spec_with_loopback(
    cfg_p: Option<&Path>,
    defer_listen: bool,
    allow_operator_loopback: bool,
) -> PluginSpec {
    let mut spec = cfg_p
        .and_then(|p| load_plugins_from_config(Some(p)).ok())
        .and_then(|v| v.into_iter().find(|s| s.name == "net"))
        .or_else(cached_builtin_net_spec)
        .unwrap_or_else(|| PluginSpec {
            name: "net".into(),
            cmd: vec![if impromptu_core::plugin::has_builtin_plugin("net") {
                "impromptu-net".to_string()
            } else {
                resolve_bare_plugin_exe("impromptu-net")
                    .unwrap_or_else(|| PathBuf::from("impromptu-net"))
                    .display()
                    .to_string()
            }],
            handshake: Some(true),
            ..Default::default()
        });
    spec.allowed = CapabilitySet([Capability::EventsEmit].into_iter().collect());
    spec.emit_allow = vec!["*".into()];
    if let Some(cp) = cfg_p.filter(|p| p.is_file()) {
        let host = impromptu_core::plugin::HostContext {
            config_path: Some(cp.to_path_buf()),
            ..spec.host.clone()
        };
        impromptu_core::plugin::apply_host_and_config(
            std::slice::from_mut(&mut spec),
            &host,
            &std::collections::BTreeMap::new(),
        );
    }
    if allow_operator_loopback
        && spec.group_configs.get("safe_net").is_none_or(|e| e.enabled && e.config.is_null())
    {
        // Explicit human operator CLI `imp emit --target` and internal local UI health probes
        // legitimately target loopback peers while still enforcing cloud metadata, RFC1918
        // private-CIDR, and any explicit `[plugins.safe_net]` rules.
        spec.group_configs.insert(
            "safe_net".into(),
            impromptu_core::plugin::GroupConfigEntry {
                enabled: true,
                config: json!({ "allow_hosts": ["127.0.0.1", "localhost", "::1"] }),
            },
        );
    }
    if defer_listen && !spec.cmd.iter().any(|a| a == "--defer-listen") {
        spec.cmd.push("--defer-listen".into());
    }
    spec
}

fn resolve_net_plugin_spec(cfg_p: Option<&Path>, defer_listen: bool) -> PluginSpec {
    resolve_net_plugin_spec_with_loopback(cfg_p, defer_listen, false)
}

async fn call_net_rpc(
    cfg_p: Option<&Path>,
    method: &str,
    params: Value,
    timeout: Duration,
    allow_operator_loopback: bool,
) -> NetRes<Value> {
    let spec = resolve_net_plugin_spec_with_loopback(cfg_p, true, allow_operator_loopback);
    let mut exec = ExecPlugins::from_specs(vec![spec]);
    exec.prepare().await?;
    let res = match exec.plugin_proxy("net") {
        Some(proxy) => proxy.call_rpc(method, params, Some(timeout)).await,
        None => Err("impromptu-net plugin did not prepare".into()),
    };
    exec.shutdown().await;
    res
}

fn net_emit_func(
    scheme: &str,
    tk: Option<String>,
    cp: Option<PathBuf>,
    to_secs: u64,
    operator_cli_emit: bool,
) -> Func {
    Func::on(format!("emit.{scheme}"), std::iter::empty::<&str>(), move |inp, _| {
        let (tk, cp) = (tk.clone(), cp.clone());
        async move {
            let target = inp.name.clone();
            let is_loopback_target = operator_cli_emit && is_exact_loopback_http_url(&target);
            let ev = input_to_event(inp);
            let mut params = json!({
                "target": target,
                "kind": ev.kind,
                "payload": ev.payload,
                "priority": ev.priority,
                "bearer_token": tk,
                "timeout_secs": to_secs,
            });
            let ev_parts = ev.parts();
            if !ev_parts.is_empty() {
                params["parts"] = serde_json::to_value(&ev_parts).map_err(|e| e.to_string())?;
            }
            call_net_rpc(
                cp.as_deref(),
                "net/emit",
                params,
                Duration::from_secs(to_secs.saturating_add(5)),
                is_loopback_target,
            )
            .await?;
            Ok(Output::default())
        }
    })
}

pub fn wire_client(
    ctx: &mut Context,
    cfg: &NetEventsConfig,
    event_router: &Arc<EventRouter>,
    emit_tool: bool,
) {
    let to_secs = cfg.timeout_secs.unwrap_or(10).max(1);
    let def = trimmed(cfg.outbound_bearer_token.as_deref()).map(String::from);
    let trusted = ctx.trusted();
    let cfg_p = config_path(&trusted);
    let operator_cli_emit =
        trusted.get("operator_cli_emit").and_then(Value::as_str) == Some("true");
    for (scheme, func) in lock_or_recover(&event_router.routes).iter() {
        ctx.emit_handler(scheme.clone(), func.clone());
    }
    for scheme in ["unix", "http", "https"] {
        let handler = net_emit_func(scheme, def.clone(), cfg_p.clone(), to_secs, operator_cli_emit);
        ctx.emit_handler(scheme, handler.clone());
        event_router.router.register(scheme, handler);
    }
    if cfg.emit_tool || emit_tool {
        ctx.tool(emit_event_tool(event_router));
    }
    let er_obs = event_router.clone();
    ctx.on("net-events.lifecycle", ["turn.start", "app.shutdown"], move |i, _| {
        let is_child = i.ctx().is_some_and(|c| c.trusted().contains_key("spawn_id"));
        if !is_child {
            if i.event.kind == "turn.start" {
                er_obs.router.reset_depth();
            } else {
                er_obs.router.detach();
            }
        }
        async { Ok(Output::default()) }
    });
    let er_src = event_router.clone();
    ctx.source_with_ctx(move |ac, sink, stop| {
        if !ac.trusted().contains_key("spawn_id") {
            er_src.router.attach(sink, stop.child_token());
        }
        async {}
    });
}

/// Probes an HTTP endpoint for a 2xx response within `to` via OOP `impromptu-net` `net/probe`.
pub async fn probe_http_ok(url: &str, to: Duration) -> bool {
    let ms = u64::try_from(to.as_millis()).unwrap_or(500).max(1);
    let is_loopback = is_exact_loopback_http_url(url);
    call_net_rpc(
        None,
        "net/probe",
        json!({ "url": url, "timeout_ms": ms }),
        to.saturating_add(Duration::from_secs(2)),
        is_loopback,
    )
    .await
    .is_ok_and(|v| v["ok"].as_bool() == Some(true))
}

/// Serves inbound `/events` HTTP/Unix listeners via the OOP `impromptu-net` plugin,
/// delivering inbound `EmitMsg` payloads directly into `ctx`'s `EventQueue` / `EmitRouter`.
pub async fn serve_via_net_plugin(
    ctx: &mut Context,
    bin_name: &str,
    nc: NetEventsConfig,
) -> NetRes<()> {
    let cfg_p = config_path(&ctx.trusted());
    let spec = resolve_net_plugin_spec(cfg_p.as_deref(), true);
    let mut exec = ExecPlugins::from_specs(vec![spec]);
    exec.prepare().await?;
    let Some(proxy) = exec.plugin_proxy("net") else {
        exec.shutdown().await;
        return Err("impromptu-net plugin did not prepare".into());
    };
    let res = proxy
        .call_rpc(
            "net/serve",
            json!({
                "http_listen": nc.http_listen,
                "unix_listen": nc.unix_listen,
                "bearer_token": nc.bearer_token,
            }),
            Some(Duration::from_secs(10)),
        )
        .await;
    let bound = match res {
        Ok(v) => v,
        Err(e) => {
            exec.shutdown().await;
            return Err(e);
        }
    };
    if let Some(addr) = bound["http_addr"].as_str() {
        println!("[{bin_name}] Serving HTTP /events on http://{addr}/events");
    }
    if let Some(path) = bound["unix_path"].as_str() {
        println!("[{bin_name}] Serving Unix /events on unix://{path}");
    }
    exec.register(ctx);
    ctx.source(|sink, stop| async move {
        tokio::select! {
            _ = stop.cancelled() => {}
            _ = impromptu_core::child::wait_shutdown_signal() => {
                sink.push(Event::new("shutdown", json!({"reason": "signal"})).with_priority(100));
            }
        }
    });
    match ctx.run().await {
        Err(e) if e != "force shutdown" && e != "cancelled" => Err(e),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod loopback_url_tests {
    use super::is_exact_loopback_http_url;

    #[test]
    fn r1_p1_exact_loopback_url_handles_case_and_rejects_userinfo_tricks() {
        for ok in [
            "http://127.0.0.1:8080/events",
            "HTTP://127.0.0.1:8080/events",
            "HTTPS://localhost:9000/hook",
            "http://[::1]:7700/events",
            "Http://127.0.0.1/events?x=a@b",
        ] {
            assert!(is_exact_loopback_http_url(ok), "expected loopback true: {ok}");
        }
        for bad in [
            "http://127.0.0.1@169.254.169.254/",
            "HTTP://localhost:80@169.254.169.254/computeMetadata/v1/",
            "http://127.0.0.1\\@169.254.169.254/",
            "http://127.0.0.1.evil.com/events",
            "http://127.0.0.2:8080/events",
            "http://169.254.169.254/events",
            "ftp://127.0.0.1/events",
            "http://127.0.0.1:99999/events",
            "http://127.0.0.1:/events",
        ] {
            assert!(!is_exact_loopback_http_url(bad), "expected loopback false: {bad}");
        }
    }
}
