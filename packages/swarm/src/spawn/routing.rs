//! URI-based event routing (`agent://`, `inproc://`, `proc://`, `stdio://`, `unix://`,
//! remote & external schemes) and escalation handling for `Spawn`.

use super::inproc::caller_principal_from_ctx_ref;
use super::types::{
    intersect_opt_peers, is_peer_allowed_roles, read_trusted_allowed_peers, AgentReloadArgs,
    EscalationAction, RemoteHandle, RemoteTransport,
};
use super::uri::{
    parse_agent_uri, parse_emit_scheme, parse_target_uri, validate_endpoint_uri, ParsedTargetUri,
};
use super::{
    ActiveRuntime, SpawnHandle, AGENT_SCHEME, EVENT_TRACE_ESCALATION, INPROC_SCHEME, PROC_SCHEME,
    STDIO_SCHEME, UNIX_SCHEME,
};
use impromptu_core::{lock_or_recover, Context, Event, EventQueue, Func, Input, Output};
use impromptu_core::tool::ContextToolExt;
use serde_json::{json, Value};
use std::io::Write as _;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub(super) fn register_emit_handlers(h: &SpawnHandle, ctx: &mut Context) {
    let h_route = h.clone();
    ctx.emit_handler(
        AGENT_SCHEME,
        impromptu_core::annotate_contract(
            Func::on("spawn.route_agent", std::iter::empty::<&str>(), move |inp: Input, _| {
                let h = h_route.clone();
                async move {
                    let target = parse_agent_uri(&inp.name)?;
                    h.deliver_agent_event_with_ctx(inp.ctx.as_deref(), &target, inp.event)
                        .await?;
                    Ok(Output::default())
                }
            }),
            "Deliver an event to a local inproc/proc/stdio child, remote transport actor, external endpoint, or parent via agent://<id>.",
            &[],
            &[],
            &[],
            &[],
        ),
    );
    for (scheme, fname, desc) in [
        (
            INPROC_SCHEME,
            "spawn.route_inproc",
            "Deliver an event to a local in-process forked actor via inproc://<id>.",
        ),
        (
            PROC_SCHEME,
            "spawn.route_proc",
            "Deliver an event to a local supervised OS child process via proc://<id>.",
        ),
        (
            STDIO_SCHEME,
            "spawn.route_stdio",
            "Deliver a newline-delimited JSON event to a supervised stdio subprocess via stdio://...",
        ),
    ] {
        let hs = h.clone();
        ctx.emit_handler(
            scheme,
            impromptu_core::annotate_contract(
                Func::on(fname, std::iter::empty::<&str>(), move |inp: Input, _| {
                    let hs = hs.clone();
                    async move {
                        hs.deliver_uri_event_with_ctx(inp.ctx.as_deref(), &inp.name, inp.event)
                            .await?;
                        Ok(Output::default())
                    }
                }),
                desc,
                &[],
                &[],
                &[],
                &[],
            ),
        );
    }
    #[cfg(unix)]
    if !ctx.emit_router().has_scheme(UNIX_SCHEME) {
        ctx.emit_handler(
            UNIX_SCHEME,
            impromptu_core::annotate_contract(
                Func::on("spawn.route_unix", std::iter::empty::<&str>(), move |inp: Input, _| {
                    async move {
                        match parse_target_uri(&inp.name)? {
                            ParsedTargetUri::Unix { path, uri } => {
                                deliver_unix_event(&path, &uri, &inp.event).await?;
                                Ok(Output::default())
                            }
                            other => Err(format!(
                                "expected unix:// target URI, got '{}'",
                                other.as_str()
                            )),
                        }
                    }
                }),
                "Deliver a newline-delimited JSON event to a Unix domain socket via unix:///path/to.sock.",
                &[],
                &[],
                &[],
                &[],
            ),
        );
    }
    for rs in h.registered_remote_schemes() {
        let hr = h.clone();
        let fname = format!("spawn.route_{rs}");
        ctx.emit_handler(
            rs,
            Func::on(fname, std::iter::empty::<&str>(), move |inp: Input, _| {
                let hr = hr.clone();
                async move {
                    hr.deliver_uri_event_with_ctx(inp.ctx.as_deref(), &inp.name, inp.event).await?;
                    Ok(Output::default())
                }
            }),
        );
    }
}

impl SpawnHandle {
    /// Delivers `event` to a validated URI target (`inproc://<id>`, `proc://<id>`, `stdio://...`,
    /// `agent://<id>`, a registered `RemoteTransport` scheme URI, or any external scheme registered
    /// on the parent `Context`'s `EmitRouter` such as `unix:///...`, `http(s)://...`, or `ui://...`).
    pub async fn deliver_uri_event(&self, raw_uri: &str, event: Event) -> Result<(), String> {
        self.deliver_uri_event_with_ctx(None, raw_uri, event).await
    }

    pub async fn deliver_uri_event_with_ctx(
        &self,
        caller_ctx: Option<&Context>,
        raw_uri: &str,
        event: Event,
    ) -> Result<(), String> {
        let parsed = parse_target_uri(raw_uri)?;
        if !matches!(parsed, ParsedTargetUri::Agent { .. }) {
            let cfg = self.config();
            let sender = caller_ctx
                .and_then(caller_principal_from_ctx_ref)
                .unwrap_or_else(|| cfg.self_principal.clone());
            let target_p = self.resolve_registered_uri_target(&parsed);
            self.check_peer_acl_opt(caller_ctx, &sender, target_p.as_deref(), parsed.as_str())?;
        }
        match parsed {
            ParsedTargetUri::Agent { principal, .. } => {
                self.deliver_agent_event_with_ctx(caller_ctx, &principal, event).await
            }
            ParsedTargetUri::Inproc { principal, uri, .. } => {
                let queue = {
                    let g = lock_or_recover(&self.shared.active);
                    match g.get(&principal).map(|e| &e.runtime) {
                        Some(ActiveRuntime::Inproc { queue, .. }) => Some(queue.clone()),
                        _ => None,
                    }
                };
                match queue {
                    Some(q) => {
                        q.push(event);
                        Ok(())
                    }
                    None => Err(format!("unknown or offline inproc actor '{uri}'")),
                }
            }
            ParsedTargetUri::Proc { principal, uri } => {
                self.deliver_proc_uri(caller_ctx, &principal, &uri, event).await
            }
            ParsedTargetUri::Stdio { ref principal, ref uri, .. } => {
                self.deliver_stdio_uri(principal.as_deref(), uri, &event)
            }
            #[cfg(unix)]
            ParsedTargetUri::Unix { path, uri } => {
                let has_route = self
                    .shared
                    .base_ctx
                    .read()
                    .unwrap_or_else(|e| e.into_inner())
                    .as_ref()
                    .is_some_and(|c| c.emit_router().has_scheme(UNIX_SCHEME));
                if has_route {
                    self.emit_external_with_ctx(caller_ctx, &uri, event).await
                } else {
                    deliver_unix_event(&path, &uri, &event).await
                }
            }
            #[cfg(not(unix))]
            ParsedTargetUri::Unix { uri, .. } => {
                Err(format!("unix:// endpoints are not supported on this platform ('{uri}')"))
            }
            other => self.deliver_remote_or_external_uri(caller_ctx, other, event).await,
        }
    }

    async fn deliver_proc_uri(
        &self,
        caller_ctx: Option<&Context>,
        principal: &str,
        uri: &str,
        event: Event,
    ) -> Result<(), String> {
        let cfg = self.config();
        let sender = caller_ctx
            .and_then(caller_principal_from_ctx_ref)
            .unwrap_or_else(|| cfg.self_principal.clone());
        if principal == cfg.self_principal {
            if let Some(ref sink) = cfg.parent_sink {
                sink.push(event);
                return Ok(());
            }
        }
        let inbox = {
            let g = lock_or_recover(&self.shared.active);
            match g.get(principal).map(|e| &e.runtime) {
                Some(ActiveRuntime::Process { scheme, inbox, .. }) if scheme == PROC_SCHEME => {
                    Some(Arc::clone(inbox))
                }
                _ => None,
            }
        };
        if let Some(ref ext) = cfg.extension {
            if ext.send_fallback(&sender, principal, event.clone(), caller_ctx).await? {
                return Ok(());
            }
        }
        match inbox {
            Some(ib) => {
                lock_or_recover(&ib).push(event);
                Ok(())
            }
            None => Err(format!("unknown or offline process actor '{uri}'")),
        }
    }

    fn deliver_stdio_uri(
        &self,
        principal: Option<&str>,
        uri: &str,
        event: &Event,
    ) -> Result<(), String> {
        let stdin = {
            let g = lock_or_recover(&self.shared.active);
            g.iter().find_map(|(id, e)| match &e.runtime {
                ActiveRuntime::Process { scheme, endpoint, stdin, .. }
                    if scheme == STDIO_SCHEME
                        && (endpoint == uri || principal.is_some_and(|p| p == id)) =>
                {
                    Some(Arc::clone(stdin))
                }
                _ => None,
            })
        };
        let Some(sin_arc) = stdin else {
            return Err(format!("unknown or offline stdio actor '{uri}'"));
        };
        let mut g = lock_or_recover(&sin_arc);
        let Some(ref mut sin) = *g else {
            return Err(format!("stdio pipe closed for '{uri}'"));
        };
        write_stdio_event(sin, event)
    }

    async fn deliver_remote_or_external_uri(
        &self,
        caller_ctx: Option<&Context>,
        other: ParsedTargetUri,
        event: Event,
    ) -> Result<(), String> {
        let scheme = other.scheme().to_string();
        let uri = other.as_str().to_string();
        let inferred = other.inferred_principal();
        let remote_match = {
            let g = lock_or_recover(&self.shared.active);
            g.iter().find_map(|(id, e)| match &e.runtime {
                ActiveRuntime::Remote { scheme: rs, transport, handle, .. }
                    if rs == &scheme
                        && (handle.endpoint == uri
                            || inferred.as_deref().is_some_and(|p| p == id)) =>
                {
                    Some((id.clone(), Arc::clone(transport), handle.clone()))
                }
                _ => None,
            })
        };
        if let Some((principal, transport, handle)) = remote_match {
            return transport.send(&principal, &handle, event).await;
        }
        if self.remote_for_scheme(&scheme).is_some() {
            return Err(format!("unknown or offline remote actor '{uri}'"));
        }
        self.emit_external_with_ctx(caller_ctx, &uri, event).await
    }

    /// Emits `event` directly to an external endpoint URI (`unix:///...`, `http(s)://...`,
    /// `ui://...`, etc.) through the parent `Context`'s `EmitRouter`.
    pub async fn emit_external(&self, uri: &str, event: Event) -> Result<(), String> {
        self.emit_external_with_ctx(None, uri, event).await
    }

    pub(super) async fn emit_external_with_ctx(
        &self,
        caller_ctx: Option<&Context>,
        uri: &str,
        event: Event,
    ) -> Result<(), String> {
        let validated = validate_endpoint_uri(uri)?;
        let scheme = parse_emit_scheme(&validated)
            .ok_or_else(|| format!("invalid external endpoint URI '{validated}'"))?;
        if matches!(scheme.as_str(), INPROC_SCHEME | PROC_SCHEME | STDIO_SCHEME | AGENT_SCHEME)
            || self.remote_for_scheme(&scheme).is_some()
        {
            return Err(format!(
                "endpoint '{validated}' is a spawn scheme, not an external emit target"
            ));
        }
        let route_ctx = match caller_ctx {
            Some(c) if c.emit_router().has_scheme(&scheme) => c.clone(),
            _ => {
                self.shared.base_ctx.read().unwrap_or_else(|e| e.into_inner()).clone().ok_or_else(
                    || format!("no registered Context to route external URI '{validated}'"),
                )?
            }
        };
        if !route_ctx.emit_router().has_scheme(&scheme) {
            return Err(format!("unsupported external URI scheme '{scheme}' in '{validated}'"));
        }
        let _ = route_ctx.emit(event, Some(&[validated.as_str()])).await?;
        Ok(())
    }

    /// Delivers `event` to `agent://<target>` (parent, local `inproc`/`proc`/`stdio` child, remote
    /// transport handle, registered zero-supervision external endpoint, or extension fallback).
    pub async fn deliver_agent_event(&self, target: &str, event: Event) -> Result<(), String> {
        self.deliver_agent_event_with_ctx(None, target, event).await
    }

    pub async fn deliver_agent_event_with_ctx(
        &self,
        caller_ctx: Option<&Context>,
        target: &str,
        event: Event,
    ) -> Result<(), String> {
        let cfg = self.config();
        let sender = caller_ctx
            .and_then(caller_principal_from_ctx_ref)
            .unwrap_or_else(|| cfg.self_principal.clone());
        let target_uri = format!("{AGENT_SCHEME}://{target}");
        self.check_peer_acl(caller_ctx, &sender, target, &target_uri)?;
        if target == cfg.self_principal {
            if let Some(ref sink) = cfg.parent_sink {
                sink.push(event);
                return Ok(());
            }
            return Err(format!("agent://{target} has no attached parent event queue"));
        }

        enum Dest {
            Inproc(EventQueue),
            Proc(Arc<Mutex<Vec<Event>>>),
            Stdio(Arc<Mutex<Option<std::process::ChildStdin>>>),
            Remote(Arc<dyn RemoteTransport>, RemoteHandle),
            External(String),
            Missing,
        }
        let dest = {
            let g = lock_or_recover(&self.shared.active);
            match g.get(target).map(|e| &e.runtime) {
                Some(ActiveRuntime::Inproc { queue, .. }) => Dest::Inproc(queue.clone()),
                Some(ActiveRuntime::Process { scheme, stdin, .. }) if scheme == STDIO_SCHEME => {
                    Dest::Stdio(Arc::clone(stdin))
                }
                Some(ActiveRuntime::Process { inbox, .. }) => Dest::Proc(Arc::clone(inbox)),
                Some(ActiveRuntime::Remote { transport, handle, .. }) => {
                    Dest::Remote(Arc::clone(transport), handle.clone())
                }
                None => lock_or_recover(&self.shared.externals)
                    .get(target)
                    .map(|ext| Dest::External(ext.endpoint.clone()))
                    .unwrap_or(Dest::Missing),
            }
        };

        match dest {
            Dest::Inproc(q) => {
                q.push(event);
                Ok(())
            }
            Dest::Stdio(stdin) => {
                let mut g = lock_or_recover(&stdin);
                let Some(ref mut sin) = *g else {
                    return Err(format!("stdio pipe closed for 'agent://{target}'"));
                };
                write_stdio_event(sin, &event)
            }
            Dest::Proc(inbox) => {
                if let Some(ref ext) = cfg.extension {
                    if ext.send_fallback(&sender, target, event.clone(), caller_ctx).await? {
                        return Ok(());
                    }
                }
                lock_or_recover(&inbox).push(event);
                Ok(())
            }
            Dest::Remote(transport, rh) => transport.send(target, &rh, event).await,
            Dest::External(uri) => self.emit_external_with_ctx(caller_ctx, &uri, event).await,
            Dest::Missing => {
                if let Some(ref ext) = cfg.extension {
                    if ext.send_fallback(&sender, target, event, caller_ctx).await? {
                        return Ok(());
                    }
                }
                Err(format!("unknown or offline agent 'agent://{target}'"))
            }
        }
    }

    pub(super) async fn handle_escalation(&self, event: Event) -> Result<Output, String> {
        let cfg = self.config();
        let child = event
            .payload
            .get("agent_id")
            .or_else(|| event.payload.get("principal"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let action = cfg.escalation;
        let detail = event
            .payload
            .get("reason")
            .or_else(|| event.payload.get("error"))
            .or_else(|| event.payload.get("message"))
            .and_then(Value::as_str)
            .unwrap_or(&event.kind)
            .to_string();

        match (action, child.as_deref()) {
            (EscalationAction::NotifyParent, _) => {
                if let Some(ref sink) = cfg.parent_sink {
                    sink.push(Event::new(
                        EVENT_TRACE_ESCALATION,
                        json!({
                            "source_kind": event.kind,
                            "principal": child,
                            "action": "notify_parent",
                            "detail": detail,
                            "payload": event.payload,
                        }),
                    ));
                }
            }
            (EscalationAction::AbortChild, Some(cid)) if cid != cfg.self_principal => {
                let _ = self.stop_internal(cid, false, "escalation_abort", false).await;
            }
            (EscalationAction::RestartChild, Some(cid)) if cid != cfg.self_principal => {
                let _ = self
                    .reload(AgentReloadArgs {
                        principals: Some(vec![cid.to_string()]),
                        roles: None,
                        drain_timeout_secs: Some(cfg.reload_drain_timeout_secs),
                        max_concurrent: None,
                        reason: Some("escalation_restart".into()),
                    })
                    .await;
            }
            _ => {}
        }

        Ok(Output::default().with_emit(Event::new(
            EVENT_TRACE_ESCALATION,
            json!({
                "source_kind": event.kind,
                "principal": child,
                "action": action,
                "detail": detail,
            }),
        )))
    }

    fn check_peer_acl(
        &self,
        caller_ctx: Option<&Context>,
        sender: &str,
        target: &str,
        raw_target: &str,
    ) -> Result<(), String> {
        self.check_peer_acl_opt(caller_ctx, sender, Some(target), raw_target)
    }

    fn check_peer_acl_opt(
        &self,
        caller_ctx: Option<&Context>,
        sender: &str,
        target: Option<&str>,
        raw_target: &str,
    ) -> Result<(), String> {
        let cfg = self.config();
        let ctx_peers = match caller_ctx {
            Some(c) => read_trusted_allowed_peers(&c.trusted())?,
            None => None,
        };
        let active_peers = lock_or_recover(&self.shared.active)
            .get(sender)
            .and_then(|e| e.spec.allowed_peers.clone());
        let base_peers = if sender == cfg.self_principal {
            let base = self.shared.base_ctx.read().unwrap_or_else(|e| e.into_inner()).clone();
            match base {
                Some(ref bc) => read_trusted_allowed_peers(&bc.trusted())?,
                None => None,
            }
        } else {
            None
        };
        let eff_peers = intersect_opt_peers(
            intersect_opt_peers(base_peers.as_deref(), active_peers.as_deref()).as_deref(),
            ctx_peers.as_deref(),
        );
        let Some(peers) = eff_peers else {
            return Ok(());
        };
        let Some(target) = target else {
            if peers.iter().any(|p| p == "*") {
                return Ok(());
            }
            return Err(format!(
                "peer ACL denied: '{sender}' is not allowed to message unregistered endpoint '{raw_target}' (allowed_peers={peers:?})"
            ));
        };
        let target_roles = self.resolve_peer_roles(target, &cfg);
        if !is_peer_allowed_roles(&peers, target, &target_roles) {
            return Err(format!(
                "peer ACL denied: '{sender}' is not allowed to message '{raw_target}' (allowed_peers={peers:?})"
            ));
        }
        Ok(())
    }

    fn resolve_registered_uri_target(&self, parsed: &ParsedTargetUri) -> Option<String> {
        match parsed {
            ParsedTargetUri::Agent { principal, .. }
            | ParsedTargetUri::Inproc { principal, .. }
            | ParsedTargetUri::Proc { principal, .. } => Some(principal.clone()),
            ParsedTargetUri::Stdio { principal, uri, .. } => {
                {
                    let g = lock_or_recover(&self.shared.active);
                    if let Some((id, _)) = g.iter().find(|(id, e)| match &e.runtime {
                        ActiveRuntime::Process { scheme, endpoint, .. } => {
                            scheme == STDIO_SCHEME
                                && (endpoint == uri
                                    || principal.as_deref().is_some_and(|p| p == *id))
                        }
                        _ => false,
                    }) {
                        return Some(id.clone());
                    }
                }
                let ex = lock_or_recover(&self.shared.externals);
                ex.iter().find(|(_, e)| e.endpoint == *uri).map(|(id, _)| id.clone())
            }
            ParsedTargetUri::Unix { uri, .. } | ParsedTargetUri::Other { uri, .. } => {
                {
                    let ex = lock_or_recover(&self.shared.externals);
                    if let Some((id, _)) = ex.iter().find(|(_, e)| e.endpoint == *uri) {
                        return Some(id.clone());
                    }
                }
                let g = lock_or_recover(&self.shared.active);
                g.iter().find_map(|(id, e)| match &e.runtime {
                    ActiveRuntime::Process { endpoint, .. } if endpoint == uri => Some(id.clone()),
                    ActiveRuntime::Remote { handle, .. } if handle.endpoint == *uri => {
                        Some(id.clone())
                    }
                    _ => None,
                })
            }
        }
    }

    fn resolve_peer_roles(&self, target: &str, cfg: &super::types::SpawnConfig) -> Vec<String> {
        let mut roles = Vec::new();
        let mut push_role = |raw: &str| {
            let trimmed = raw.trim();
            if !trimmed.is_empty()
                && !roles.iter().any(|r: &String| r.eq_ignore_ascii_case(trimmed))
            {
                roles.push(trimmed.to_string());
            }
        };
        if let Some(r) =
            lock_or_recover(&self.shared.active).get(target).and_then(|e| e.spec.role.clone())
        {
            push_role(&r);
        }
        if let Some(r) =
            lock_or_recover(&self.shared.externals).get(target).and_then(|e| e.spec.role.clone())
        {
            push_role(&r);
        }
        if target == cfg.self_principal {
            let base = self.shared.base_ctx.read().unwrap_or_else(|e| e.into_inner()).clone();
            if let Some(r) = base.and_then(|bc| {
                bc.trusted()
                    .get("role")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
            }) {
                push_role(&r);
            }
            if cfg.is_lead {
                push_role("lead");
            }
        }
        if let Some(ref ext) = cfg.extension {
            for r in ext.lookup_actor_roles(target) {
                push_role(&r);
            }
        }
        roles
    }
}

#[cfg(unix)]
async fn deliver_unix_event(path: &Path, uri: &str, event: &Event) -> Result<(), String> {
    use tokio::io::AsyncWriteExt as _;

    let mut frame = serde_json::to_vec(event).map_err(|e| format!("unix encode '{uri}': {e}"))?;
    frame.push(b'\n');
    let io_timeout = Duration::from_secs(5);
    let mut stream = tokio::time::timeout(io_timeout, tokio::net::UnixStream::connect(path))
        .await
        .map_err(|_| format!("unix connect timed out for '{uri}'"))?
        .map_err(|e| format!("unix connect failed for '{uri}': {e}"))?;
    tokio::time::timeout(io_timeout, async {
        stream.write_all(&frame).await?;
        stream.shutdown().await
    })
    .await
    .map_err(|_| format!("unix write timed out for '{uri}'"))?
    .map_err(|e| format!("unix write failed for '{uri}': {e}"))
}

pub(super) fn write_stdio_event(
    stdin: &mut std::process::ChildStdin,
    event: &Event,
) -> Result<(), String> {
    let mut line = serde_json::to_vec(event).map_err(|e| format!("encode stdio event: {e}"))?;
    line.push(b'\n');
    stdin.write_all(&line).map_err(|e| format!("write stdio event: {e}"))?;
    stdin.flush().map_err(|e| format!("flush stdio event: {e}"))
}
